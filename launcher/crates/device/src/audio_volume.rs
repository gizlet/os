//! Shared Linux audio volume control:
//! - Onboard speaker / 3.5 mm headphones: `< 0.5 ms` in-process `libasound.so.2`
//!   hardware mixer (`Master` / `DAC` + analog-first `Line Out` on H700, with
//!   `amixer` fallback) paired with PipeWire's LADSPA `gizlet_boost:gain_db`
//!   and `gizlet_boost:hpf_hz` filter-chain controls while keeping
//!   `gizlet_hw_onboard` and `gizlet_onboard_sink` at digital unity (`1.0`).
//! - Bluetooth A2DP & USB Audio sinks: direct in-process PipeWire `PwManager`
//!   Device `SPA_PARAM_Route` (`save = true`) volume/mute control (falling back
//!   to Node `SPA_PARAM_Props`) with cubic perceptual curve matching
//!   WirePlumber (`level^3`).
//!
//! Lives in the raylib/Mesa-free library crate so `gizlet-launcher`,
//! `gizlet-system-ui`, `gizlet-castd`, and `gizlet host` share one calibrated
//! volume curve without linking `libraylib` or Mesa into resident daemons.

#[cfg(target_os = "linux")]
use std::ffi::{CStr, CString};
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
const EV_SW: u8 = 0x05;
#[cfg(target_os = "linux")]
const SW_HEADPHONE_INSERT: usize = 0x02;
#[cfg(target_os = "linux")]
const IOC_READ: u32 = 2;

#[cfg(target_os = "linux")]
const fn ioc_read(ty: u8, nr: u8, size: usize) -> libc::c_ulong {
    (((IOC_READ) << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
}

#[cfg(target_os = "linux")]
const EVIOCGBIT_SW_8: libc::c_ulong = ioc_read(b'E', 0x20 + EV_SW, 8);
#[cfg(target_os = "linux")]
const EVIOCGSW_8: libc::c_ulong = ioc_read(b'E', 0x1b, 8);

/// Queries the kernel headphone-jack switch without spawning `amixer` or
/// keeping an unread evdev client descriptor open while idle.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub struct JackSwitch {
    path: Option<PathBuf>,
    probed: bool,
}

#[cfg(target_os = "linux")]
impl JackSwitch {
    fn find_jack() -> Option<PathBuf> {
        let entries = fs::read_dir("/dev/input").ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with("event") {
                continue;
            }
            let path = entry.path();
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            let mut bits = [0u8; 8];
            let rc = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGBIT_SW_8, bits.as_mut_ptr()) };
            if rc >= 0 && ((bits[SW_HEADPHONE_INSERT / 8] >> (SW_HEADPHONE_INSERT % 8)) & 1) != 0 {
                return Some(path);
            }
        }
        None
    }

    fn query(path: &Path) -> Option<bool> {
        let file = fs::File::open(path).ok()?;
        let mut bits = [0u8; 8];
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGSW_8, bits.as_mut_ptr()) };
        if rc < 0 {
            return None;
        }
        Some(((bits[SW_HEADPHONE_INSERT / 8] >> (SW_HEADPHONE_INSERT % 8)) & 1) != 0)
    }

    pub fn headphones_inserted(&mut self) -> bool {
        if self.path.is_none() && !self.probed {
            self.path = Self::find_jack();
            self.probed = true;
        }
        if let Some(path) = self.path.as_ref() {
            if let Some(inserted) = Self::query(path) {
                return inserted;
            }
            self.path = Self::find_jack();
            if let Some(path) = self.path.as_ref() {
                if let Some(inserted) = Self::query(path) {
                    return inserted;
                }
            }
        }
        false
    }
}

/// Preferred ALSA playback volume control names in priority order.
pub const PREFERRED_CONTROLS: [&str; 9] = [
    "Master",
    "Playback",
    "PCM",
    "Headphone",
    "Headset",
    "Speaker",
    "DAC",
    "Digital",
    "Line",
];

/// Output volume control interface shared between the Launcher and `volume_keys`.
pub trait VolumeLevel: Send {
    fn get(&mut self) -> Option<f32>;
    fn set(&mut self, value: f32) -> Result<(), String>;
}

/// Why audio volume control is unavailable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioMissing {
    NoHardware,
    NoService(&'static str),
    Error(String),
}

/// Two-slope perceptual decibel curve with optional digital speaker boost:
/// `0` is silent, `0%..=50%` spans quieter bedtime levels (`62.5%` of the dB
/// span), and `50%..=100%` lifts mid/high handheld listening (`37.5%` of the dB
/// span) up to hardware `top` + optional PipeWire LADSPA `boost`, leaving
/// `0%..=75%` cleanly within hardware attenuation (`0 dB` boost pass-through).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    pub top: f32,
    pub span: f32,
    pub boost: f32,
}

impl Curve {
    /// Speaker headroom (dB) below hardware max reserved for direct RK817
    /// Class-D `SPKO` speaker driving (`Playback Mux = SPK` without external amp).
    /// Headphones, external-amp boards via `HP` (`R36MAX2`/`R36S V12`), and
    /// Allwinner `DAC` use `0.0 dB` headroom.
    pub const HEADROOM_DB: f32 = 4.0;
    /// Attenuation span below `top` across `0%..=100%` (deep 48 dB span so 5%
    /// quiet bedtime listening sits near -45 dB while upper steps stay crisp).
    pub const SPAN_DB: f32 = 48.0;
    /// A narrower usable range is set by percentage instead.
    pub const MIN_SPAN_DB: f32 = 12.0;
    /// Default maximum positive digital speaker boost (dB) applied via PipeWire's
    /// LADSPA `gizlet_boost` filter-chain above hardware `top` (`0.0` on
    /// headphones and Cast).
    pub const SPEAKER_BOOST_DB: f32 = 4.0;
    const KNEE_LEVEL: f32 = 0.5;
    const UPPER_SPAN_FRAC: f32 = 0.375;

    /// The curve for an onboard control from `min` to `max` dB (with default
    /// direct-speaker headroom and no digital boost).
    pub fn new(min: f32, max: f32) -> Option<Curve> {
        Self::new_with_headroom_and_boost(min, max, Self::HEADROOM_DB, 0.0)
    }

    /// The curve for a control from `min` to `max` dB with explicit `headroom_db`.
    pub fn new_with_headroom(min: f32, max: f32, headroom_db: f32) -> Option<Curve> {
        Self::new_with_headroom_and_boost(min, max, headroom_db, 0.0)
    }

    /// The curve for a control from `min` to `max` dB with explicit hardware
    /// `headroom_db` and speaker digital `boost_db`.
    pub fn new_with_headroom_and_boost(
        min: f32,
        max: f32,
        headroom_db: f32,
        boost_db: f32,
    ) -> Option<Curve> {
        let top = max - headroom_db;
        let span = Curve::SPAN_DB.min(top - min);
        (span >= Curve::MIN_SPAN_DB).then_some(Curve {
            top,
            span,
            boost: boost_db.max(0.0),
        })
    }

    fn knee_db(self) -> f32 {
        let total = self.span + self.boost;
        self.top + self.boost - total * Self::UPPER_SPAN_FRAC
    }

    /// Total target decibels (`top - span ..= top + boost`) for a 0–1 level, or
    /// `None` for silence at 0.
    pub fn db(self, value: f32) -> Option<f32> {
        (value > 0.0).then(|| {
            let v = value.clamp(0.0, 1.0);
            let eff_top = self.top + self.boost;
            let bottom = self.top - self.span;
            let knee = self.knee_db();
            if v >= Self::KNEE_LEVEL {
                knee + (eff_top - knee) * ((v - Self::KNEE_LEVEL) / (1.0 - Self::KNEE_LEVEL))
            } else {
                bottom + (knee - bottom) * (v / Self::KNEE_LEVEL)
            }
        })
    }

    /// Splits a 0–1 level into `(hw_db, boost_db)` so the hardware mixer handles
    /// all attenuation cleanly (`boost_db == 0.0` pass-through up to hardware
    /// `top`) and `gizlet_boost` only engages positive boost (`0.0..=boost`)
    /// near the top of the speaker curve.
    pub fn split_db(self, value: f32) -> Option<(f32, f32)> {
        let total = self.db(value)?;
        let hw_db = total.min(self.top);
        let boost_db = (total - self.top).clamp(0.0, self.boost);
        Some((hw_db, boost_db))
    }

    /// The 0–1 level for combined decibels; louder than `top + boost` reads as 1.
    pub fn level(self, db: f32) -> f32 {
        let eff_top = self.top + self.boost;
        let bottom = self.top - self.span;
        let knee = self.knee_db();
        if db >= knee {
            (Self::KNEE_LEVEL + (1.0 - Self::KNEE_LEVEL) * (db - knee) / (eff_top - knee))
                .clamp(0.0, 1.0)
        } else {
            (Self::KNEE_LEVEL * (db - bottom) / (knee - bottom)).clamp(0.0, 1.0)
        }
    }
}

/// Active onboard audio output characteristics used to pick hardware headroom
/// and speaker digital boost (`gizlet_boost:gain_db`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnboardPath {
    pub is_dac: bool,
    pub has_internal_speakers: bool,
    pub has_playback_mux: bool,
    pub jack_inserted: bool,
    pub cast_active: bool,
    pub has_boost_control: bool,
}

impl OnboardPath {
    /// Hardware headroom below 0 dB with user speaker tuning and optional
    /// board `/proc/device-tree/gizlet-audio` defaults/limits applied.
    ///
    /// Headphones always use `0.0 dB`. On Allwinner `DAC` boards (`H700`/`A133`),
    /// speaker level trimming lives on `Line Out`, so `DAC` headroom stays `0.0 dB`.
    pub fn headroom_db_with_board(
        self,
        tuning: crate::audio_tuning::AudioTuning,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
    ) -> f32 {
        if self.jack_inserted || self.is_dac {
            return 0.0;
        }
        let min_floor_u8 = board
            .and_then(|b| b.speaker_headroom_min_db)
            .map_or(0, |v| crate::audio_tuning::snap_headroom_db(f32::from(v)));
        let min_floor = f32::from(min_floor_u8);
        if let Some(custom) = tuning.speaker_headroom_db {
            return f32::from(custom.min(10)).max(min_floor);
        }
        if let Some(def) = board.and_then(|b| b.speaker_headroom_default_db) {
            return f32::from(crate::audio_tuning::snap_headroom_db_for(
                f32::from(def),
                min_floor_u8,
            ));
        }
        if self.has_internal_speakers || !self.has_playback_mux {
            min_floor
        } else {
            Curve::HEADROOM_DB.max(min_floor)
        }
    }

    /// Hardware headroom below 0 dB with user speaker tuning applied.
    pub fn headroom_db_with(self, tuning: crate::audio_tuning::AudioTuning) -> f32 {
        self.headroom_db_with_board(tuning, None)
    }

    /// Hardware headroom below 0 dB using board defaults:
    /// - `0.0 dB` on Allwinner `DAC` (`H700`/`A133`), headphones, external-amp
    ///   HP-routed boards (`R36MAX2`/`R36S V12` with `'Internal Speakers'`),
    ///   and cards without RK817 `'Playback Mux'`.
    /// - `Curve::HEADROOM_DB` (`4.0 dB`) only when driving direct RK817 `SPK`
    ///   (`has_playback_mux && !has_internal_speakers && !jack_inserted`).
    pub fn headroom_db(self) -> f32 {
        self.headroom_db_with(crate::audio_tuning::AudioTuning::default())
    }

    /// Digital boost above `top` via PipeWire's LADSPA `gizlet_boost` node
    /// with user tuning and optional board `/proc/device-tree/gizlet-audio`
    /// defaults/cap applied. Always `0.0 dB` when headphones are inserted,
    /// Cast is active, or the filter-chain node is absent.
    pub fn boost_db_with_board(
        self,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
    ) -> f32 {
        if !self.has_boost_control || self.jack_inserted || self.cast_active {
            return 0.0;
        }
        let plugin_cap = crate::audio_tuning::AudioTuningCaps::max_boost_step_for(max_boost_db);
        let eff_max_u8 = match board.and_then(|b| b.speaker_boost_max_db) {
            Some(cap) => {
                crate::audio_tuning::AudioTuningCaps::max_boost_step_for(f32::from(cap))
                    .min(plugin_cap)
            }
            None => plugin_cap,
        };
        let default_boost = crate::audio_tuning::snap_boost_db(
            f32::from(
                board
                    .and_then(|b| b.speaker_boost_default_db)
                    .unwrap_or(crate::audio_tuning::DEFAULT_BOOST_DB),
            ),
            eff_max_u8,
        );
        tuning.effective_boost_db_with_default(f32::from(eff_max_u8), default_boost)
    }

    /// Digital boost above `top` via PipeWire's LADSPA `gizlet_boost` node
    /// with user tuning applied and capped at the installed plugin's `max_boost_db`.
    pub fn boost_db_with(self, tuning: crate::audio_tuning::AudioTuning, max_boost_db: f32) -> f32 {
        self.boost_db_with_board(tuning, max_boost_db, None)
    }

    /// Digital boost above `top` using the default `Curve::SPEAKER_BOOST_DB` ceiling.
    pub fn boost_db(self) -> f32 {
        self.boost_db_with(crate::audio_tuning::AudioTuning::default(), Curve::SPEAKER_BOOST_DB)
    }

    /// Target high-pass filter cutoff (Hz) for `gizlet_boost:hpf_hz`:
    /// 200 Hz on onboard speakers to protect small drivers from sub-bass
    /// over-excursion, bypassed (`0.0 Hz`) on 3.5 mm headphones and Cast.
    pub fn hpf_hz(self) -> f32 {
        if self.has_boost_control && !self.jack_inserted && !self.cast_active {
            crate::pipewire::SPEAKER_HPF_HZ
        } else {
            crate::pipewire::HPF_BYPASS_HZ
        }
    }

    pub fn curve_with_tuning_and_board(
        self,
        min: f32,
        max: f32,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
    ) -> Option<Curve> {
        Curve::new_with_headroom_and_boost(
            min,
            max,
            self.headroom_db_with_board(tuning, board),
            self.boost_db_with_board(tuning, max_boost_db, board),
        )
    }

    pub fn curve_with_tuning(
        self,
        min: f32,
        max: f32,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
    ) -> Option<Curve> {
        self.curve_with_tuning_and_board(min, max, tuning, max_boost_db, None)
    }

    pub fn curve(self, min: f32, max: f32) -> Option<Curve> {
        Curve::new_with_headroom_and_boost(min, max, self.headroom_db(), self.boost_db())
    }
}

/// Lowest `Line Out` raw step used during analog-first attenuation on Allwinner
/// H700 (`2/31 = -43.5 dB`, safely above raw `0..=1` mute endpoints).
pub const ANALOG_FIRST_LINE_OUT_FLOOR: u8 = 2;

/// ALSA TLV mute sentinel (`SND_CTL_TLV_DB_GAIN_MUTE`, `-99999.99 dB` in
/// centi-dB). Controls with mute endpoints report this sentinel for their mute
/// raw value(s) and minimum dB bound.
pub const ALSA_TLV_DB_GAIN_MUTE: i64 = -9_999_999;

/// Default step size (dB per raw integer step) for Allwinner `Line Out`.
pub const DEFAULT_LINE_OUT_STEP_DB: f32 = 1.5;

/// Computes the positive dB-per-step slope of an ALSA `Line Out` control
/// across non-mute raw steps, excluding `SND_CTL_TLV_DB_GAIN_MUTE` endpoints
/// (such as Allwinner H700 `sun50i-h616-codec`, where raw `0..=1` are mute and
/// `2..=31` span `-43.5..0.0 dB` at `1.5 dB/step`).
pub fn compute_line_out_step_db(
    raw_min: i64,
    raw_max: i64,
    mut ask_centi_db: impl FnMut(i64) -> Option<i64>,
) -> f32 {
    if raw_max <= raw_min {
        return DEFAULT_LINE_OUT_STEP_DB;
    }
    let Some(hi_cb) = ask_centi_db(raw_max).filter(|&cb| cb > ALSA_TLV_DB_GAIN_MUTE) else {
        return DEFAULT_LINE_OUT_STEP_DB;
    };
    let start = if raw_max > i64::from(ANALOG_FIRST_LINE_OUT_FLOOR) {
        raw_min.max(i64::from(ANALOG_FIRST_LINE_OUT_FLOOR))
    } else {
        raw_min
    };
    for raw in start..raw_max {
        if let Some(lo_cb) = ask_centi_db(raw) {
            if lo_cb > ALSA_TLV_DB_GAIN_MUTE && hi_cb > lo_cb {
                let step = (hi_cb - lo_cb) as f32 / (100.0 * (raw_max - raw) as f32);
                if step.is_finite() && step > 0.0 {
                    return step;
                }
            }
        }
    }
    DEFAULT_LINE_OUT_STEP_DB
}

/// Parses the non-mute dB-per-step slope from `amixer cget` output for
/// `Line Out`, handling both `dBrange-` (with mute lower sub-ranges) and
/// single `dBscale-` controls while ignoring `SND_CTL_TLV_DB_GAIN_MUTE`.
pub fn parse_amixer_line_out_step_db(out: &str, hw_max: i64) -> f32 {
    let field = |line: &str, key: &str| -> Option<f32> {
        let rest = &line[line.find(key)? + key.len()..];
        rest.split(|c| c == ',' || c == ' ')
            .next()?
            .trim_end_matches("dB")
            .parse()
            .ok()
    };
    let mut best_scale_step = None;
    for line in out.lines() {
        if line.contains("dBscale-") {
            if let Some(step) = field(line, ",step=").filter(|s| s.is_finite() && *s > 0.0) {
                best_scale_step = Some(step);
            }
        }
    }
    if let Some(step) = best_scale_step {
        return step;
    }
    if hw_max > 0 {
        if let Some((lo_min, lo_max)) = db_range(out) {
            let mute_floor_db = ALSA_TLV_DB_GAIN_MUTE as f32 / 100.0 + 1.0;
            if lo_min > mute_floor_db && lo_max > lo_min {
                let step = (lo_max - lo_min) / hw_max as f32;
                if step.is_finite() && step > 0.0 {
                    return step;
                }
            }
        }
    }
    DEFAULT_LINE_OUT_STEP_DB
}

/// Target gain split across Allwinner `Line Out` (`1.5 dB/step`) and digital
/// `DAC` (`1.16 dB/step`) for low-noise analog-first attenuation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnalogFirstSplit {
    pub line_out_step: u8,
    pub dac_db: f32,
}

/// Monotonic write ordering ("attenuate first, compensate second") so neither
/// analog `Line Out` nor digital `DAC` produces a momentary loudness spike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalogFirstWriteOrder {
    /// Lower `Line Out` first, then adjust `DAC`.
    LineOutThenDac,
    /// Adjust `DAC` first, then raise `Line Out`.
    DacThenLineOut,
    /// `Line Out` unchanged; only update `DAC`.
    DacOnly,
}

/// Returns the active `Line Out` ceiling step when a board uses `DAC` +
/// board-declared `Line Out` (Allwinner H700). Returns `None` on RK817,
/// unconfigured boards, and A133 Brick Pro (whose `/gizlet-audio` omits
/// `line-out-*` because speakers/headphones share `HPOUT`).
pub fn analog_first_line_out_ceil(
    is_dac: bool,
    line_out_hw_max: Option<i64>,
    tuning: crate::audio_tuning::AudioTuning,
    headphones: bool,
    board: Option<crate::audio_tuning::BoardAudioConfig>,
) -> Option<u8> {
    if !is_dac {
        return None;
    }
    let hw_max = line_out_hw_max.filter(|&m| m >= i64::from(ANALOG_FIRST_LINE_OUT_FLOOR))?;
    let board = board.filter(crate::audio_tuning::BoardAudioConfig::declares_line_out)?;
    let hw_max_u8 = hw_max.min(i64::from(u8::MAX)) as u8;
    let max_spk = board.line_out_max.unwrap_or(hw_max_u8).min(hw_max_u8);
    let min_spk = board
        .line_out_min
        .unwrap_or(crate::audio_tuning::LINE_OUT_MIN_SAFE)
        .min(max_spk.saturating_sub(1));
    if headphones {
        Some(
            board
                .line_out_headphone
                .unwrap_or(hw_max_u8)
                .clamp(ANALOG_FIRST_LINE_OUT_FLOOR, hw_max_u8),
        )
    } else {
        let target = tuning
            .line_out_level
            .or(board.line_out_default)
            .unwrap_or(max_spk);
        Some(target.clamp(min_spk.max(ANALOG_FIRST_LINE_OUT_FLOOR), max_spk))
    }
}

/// Splits `hw_db` (`<= 0.0` relative to `line_out_ceil`) into analog `Line Out`
/// attenuation first (`ANALOG_FIRST_LINE_OUT_FLOOR..=line_out_ceil`) plus fine
/// digital `DAC` trim (`<= 0.0 dB`).
pub fn analog_first_split(hw_db: f32, line_out_ceil: u8, step_db: f32) -> AnalogFirstSplit {
    let step = if step_db.is_finite() && step_db > 0.0 {
        step_db
    } else {
        1.5
    };
    let ceil = line_out_ceil.max(ANALOG_FIRST_LINE_OUT_FLOOR);
    let atten_db = (-hw_db).max(0.0);
    let max_drop = ceil.saturating_sub(ANALOG_FIRST_LINE_OUT_FLOOR);
    let drop_steps = (atten_db / step).floor().clamp(0.0, f32::from(max_drop)) as u8;
    let line_out_step = ceil.saturating_sub(drop_steps);
    let lo_atten_db = f32::from(drop_steps) * step;
    let dac_db = -(atten_db - lo_atten_db).max(0.0);
    AnalogFirstSplit {
        line_out_step,
        dac_db,
    }
}

/// Reconstructs combined hardware dB (`<= 0.0` relative to `line_out_ceil`)
/// from live `DAC` dB and live `Line Out` raw step.
pub fn analog_first_total_db(
    dac_db: f32,
    line_out_step: u8,
    line_out_ceil: u8,
    step_db: f32,
) -> f32 {
    let step = if step_db.is_finite() && step_db > 0.0 {
        step_db
    } else {
        1.5
    };
    let diff = i32::from(line_out_step) - i32::from(line_out_ceil);
    dac_db + diff as f32 * step
}

/// Chooses monotonic write order when transitioning `Line Out` + `DAC`.
pub fn analog_first_write_order(cur_line_out: u8, target_line_out: u8) -> AnalogFirstWriteOrder {
    if target_line_out < cur_line_out {
        AnalogFirstWriteOrder::LineOutThenDac
    } else if target_line_out > cur_line_out {
        AnalogFirstWriteOrder::DacThenLineOut
    } else {
        AnalogFirstWriteOrder::DacOnly
    }
}

/// Parses `amixer -c <card> scontents` for onboard path indicators
/// (`has_internal_speakers`, `has_playback_mux`).
pub fn parse_scontents_onboard_flags(scontents: &str) -> (bool, bool) {
    let mut has_internal_speakers = false;
    let mut has_playback_mux = false;
    for line in scontents.lines() {
        if let Some(rest) = line.strip_prefix("Simple mixer control ") {
            let name = rest.split('\'').nth(1).unwrap_or("");
            has_internal_speakers |= name == "Internal Speakers";
            has_playback_mux |= name == "Playback Mux";
        }
    }
    (has_internal_speakers, has_playback_mux)
}

/// Returns the speaker headroom to reserve below 0 dB for a chosen mixer
/// control (`0.0` for Allwinner `DAC`).
pub fn effective_headroom_db(control: &str, headroom_db: f32) -> f32 {
    if control == "DAC" { 0.0 } else { headroom_db }
}

/// Returns whether a playback control name represents microphone sidetone /
/// capture / auxiliary monitoring rather than primary hardware playback volume.
pub fn is_ignored_playback_control(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("mic")
        || lower.contains("capture")
        || lower.contains("sidetone")
        || lower.contains("beep")
        || lower.contains("loopback")
}

/// Chooses the best playback volume control index from `names` (all of which
/// already advertise playback volume capability).
pub fn select_playback_control(names: &[String]) -> Option<usize> {
    if names.is_empty() {
        return None;
    }
    for pref in ["Master", "Playback", "PCM"] {
        if let Some(idx) = names.iter().position(|n| n == pref) {
            return Some(idx);
        }
    }
    let has_split_outputs = names.iter().any(|n| n == "Headphone")
        && names.iter().any(|n| matches!(n.as_str(), "Line Out" | "Speaker"));
    if has_split_outputs {
        if let Some(idx) = names.iter().position(|n| n == "DAC") {
            return Some(idx);
        }
    }
    for pref in PREFERRED_CONTROLS {
        if let Some(idx) = names.iter().position(|n| n == pref) {
            return Some(idx);
        }
    }
    const KEYWORDS: [&str; 10] = [
        "master",
        "playback",
        "pcm",
        "headphone",
        "headset",
        "earphone",
        "speaker",
        "dac",
        "digital",
        "line",
    ];
    for kw in KEYWORDS {
        if let Some(idx) = names.iter().position(|n| {
            !is_ignored_playback_control(n) && n.to_ascii_lowercase().contains(kw)
        }) {
            return Some(idx);
        }
    }
    if let Some(idx) = names.iter().position(|n| !is_ignored_playback_control(n)) {
        return Some(idx);
    }
    Some(0)
}

/// Extracts simple mixer control names that expose playback volume capability
/// from `amixer -c <card> scontents` output.
pub fn parse_amixer_playback_volume_controls(scontents: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in scontents.lines() {
        if let Some(rest) = line.strip_prefix("Simple mixer control ") {
            current = rest.split('\'').nth(1).map(String::from);
            continue;
        }
        let trimmed = line.trim();
        if let Some(caps) = trimmed.strip_prefix("Capabilities:") {
            let has_pvol = caps
                .split_whitespace()
                .any(|tok| matches!(tok, "pvolume" | "pvolume-joined" | "volume" | "volume-joined"));
            if has_pvol {
                if let Some(name) = current.take() {
                    out.push(name);
                }
            }
        }
    }
    out
}

/// The first `[NUMBER<suffix>` in amixer's output, such as `[70%]` or `[-28.69dB]`.
pub fn bracket(out: &str, suffix: &str) -> Option<f32> {
    out.split('[').find_map(|p| p.split_once(suffix).map(|(n, _)| n)).and_then(|n| n.parse().ok())
}

/// Returns whether `amixer sget` output shows playback muted (`[off]`).
pub fn amixer_playback_muted(out: &str) -> bool {
    out.lines().any(|line| {
        let trimmed = line.trim();
        (trimmed.starts_with("Mono:") || trimmed.starts_with("Front Left:") || trimmed.starts_with("Front Right:"))
            && trimmed.contains("Playback")
            && trimmed.contains("[off]")
    })
}

/// A control's decibel range from `amixer cget`: its `dBminmax`, `dBlinear`
/// or `dBscale` line, the last with the raw range from the type line.
pub fn db_range(out: &str) -> Option<(f32, f32)> {
    let field = |line: &str, key: &str| -> Option<f32> {
        let rest = &line[line.find(key)? + key.len()..];
        rest.split(|c| c == ',' || c == ' ').next()?.trim_end_matches("dB").parse().ok()
    };
    let db = out.lines().find(|l| l.contains("| dB"))?;
    let min = field(db, "-min=")?;
    if db.contains("dBscale-") {
        let raw = out.lines().find(|l| l.contains("type=INTEGER"))?;
        let steps = field(raw, ",max=")? - field(raw, ",min=")?;
        return Some((min, min + field(db, ",step=")? * steps));
    }
    Some((min, field(db, ",max=")?))
}

#[cfg(target_os = "linux")]
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn run_for(limit: Duration, program: &str, args: &[&str]) -> Result<String, String> {
    gizlet_base::process::run_for_with(
        limit,
        program,
        args,
        gizlet_base::process::StdinMode::Null,
        gizlet_base::process::current_tracker().as_deref(),
    )
}

#[cfg(target_os = "linux")]
struct Amixer {
    card: String,
    control: String,
    db_bounds: Option<(f32, f32)>,
    line_out_hw_max: Option<i64>,
    line_out_step_db: f32,
    has_internal_speakers: bool,
    has_playback_mux: bool,
    jack: JackSwitch,
}

#[cfg(target_os = "linux")]
impl Amixer {
    fn detect_onboard(card: &str) -> Result<Amixer, AudioMissing> {
        let cards = fs::read_to_string(Path::new("/proc/asound/cards")).unwrap_or_default();
        let cards = cards.trim();
        if cards.is_empty() || cards.contains("no soundcards") {
            return Err(AudioMissing::NoHardware);
        }
        if !on_path("amixer") {
            return Err(AudioMissing::NoService("alsa-utils"));
        }
        let mut has_internal_speakers = false;
        let mut has_playback_mux = false;
        let mut line_out_hw_max = None;
        let names = match run_for(Duration::from_secs(5), "amixer", &["-c", card, "scontents"]) {
            Ok(out) => {
                (has_internal_speakers, has_playback_mux) = parse_scontents_onboard_flags(&out);
                let parsed = crate::mixer::parse_amixer_scontents(&out);
                line_out_hw_max = parsed.line_out.map(|lo| lo.max);
                let pvols = parse_amixer_playback_volume_controls(&out);
                if pvols.is_empty() {
                    return Err(AudioMissing::NoHardware);
                }
                pvols
            }
            Err(_) => {
                let list = run_for(Duration::from_secs(5), "amixer", &["-c", card, "scontrols"])
                    .map_err(AudioMissing::Error)?;
                list.lines()
                    .filter_map(|l| l.split('\'').nth(1).map(String::from))
                    .collect()
            }
        };
        let control = select_playback_control(&names)
            .and_then(|i| names.get(i).cloned())
            .ok_or(AudioMissing::NoHardware)?;
        let db_bounds = [
            format!("name={control} Playback Volume"),
            format!("name={control} Volume"),
            format!("name={control}"),
        ]
        .iter()
        .find_map(|id| {
            run_for(Duration::from_secs(5), "amixer", &["-c", card, "cget", id])
                .ok()
                .and_then(|out| db_range(&out))
        });
        let line_out_step_db = line_out_hw_max
            .filter(|&max| max > 0)
            .and_then(|max| {
                run_for(Duration::from_secs(5), "amixer", &["-c", card, "cget", "name=Line Out Playback Volume"])
                    .ok()
                    .map(|out| parse_amixer_line_out_step_db(&out, max))
            })
            .unwrap_or(DEFAULT_LINE_OUT_STEP_DB);
        Ok(Amixer {
            card: card.to_string(),
            control,
            db_bounds,
            line_out_hw_max,
            line_out_step_db,
            has_internal_speakers,
            has_playback_mux,
            jack: JackSwitch::default(),
        })
    }

    fn current_path(
        &mut self,
        jack_override: Option<bool>,
        has_boost: bool,
        cast_active: bool,
    ) -> OnboardPath {
        OnboardPath {
            is_dac: self.control == "DAC",
            has_internal_speakers: self.has_internal_speakers,
            has_playback_mux: self.has_playback_mux,
            jack_inserted: jack_override.unwrap_or_else(|| self.jack.headphones_inserted()),
            cast_active,
            has_boost_control: has_boost,
        }
    }

    fn read_line_out_step(&self) -> Option<u8> {
        let out = run_for(Duration::from_secs(5), "amixer", &["-c", &self.card, "sget", "Line Out"]).ok()?;
        let parsed = crate::mixer::parse_amixer_scontents(&out);
        let lo = parsed.line_out?;
        u8::try_from(lo.value.clamp(0, i64::from(u8::MAX))).ok()
    }

    fn set_control(card: &str, control: &str, level: &str, sw: Option<&str>) -> Result<(), String> {
        if let Some(sw) = sw {
            if run_for(Duration::from_secs(5), "amixer", &["-q", "-c", card, "--", "sset", control, level, sw]).is_ok() {
                return Ok(());
            }
        }
        run_for(Duration::from_secs(5), "amixer", &["-q", "-c", card, "--", "sset", control, level]).map(|_| ())
    }

    fn read_level(
        &mut self,
        jack_override: Option<bool>,
        has_boost: bool,
        cast_active: bool,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
        read_boost_db: impl FnOnce() -> f32,
    ) -> Option<f32> {
        let path = self.current_path(jack_override, has_boost, cast_active);
        let curve = self
            .db_bounds
            .and_then(|(min, max)| path.curve_with_tuning_and_board(min, max, tuning, max_boost_db, board));
        let out = run_for(Duration::from_secs(5), "amixer", &["-c", &self.card, "sget", &self.control]).ok()?;
        if amixer_playback_muted(&out) {
            return Some(0.0);
        }
        let pct = bracket(&out, "%]")?;
        match (curve, bracket(&out, "dB]")) {
            (Some(_), Some(_)) if pct == 0.0 => Some(0.0),
            (Some(curve), Some(db)) => {
                let hw_db = if let Some(ceil) = analog_first_line_out_ceil(
                    path.is_dac,
                    self.line_out_hw_max,
                    tuning,
                    path.jack_inserted,
                    board,
                ) {
                    self.read_line_out_step()
                        .map_or(db, |lo| analog_first_total_db(db, lo, ceil, self.line_out_step_db))
                } else {
                    db
                };
                let boost = if curve.boost > 0.0 && hw_db >= curve.top - 0.5 {
                    read_boost_db().clamp(0.0, curve.boost)
                } else {
                    0.0
                };
                Some(curve.level(hw_db + boost))
            }
            _ => Some(pct / 100.0),
        }
    }

    fn write_level(
        &mut self,
        value: f32,
        has_boost: bool,
        cast_active: bool,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
    ) -> Result<(f32, f32), String> {
        let v = value.clamp(0.0, 1.0);
        let path = self.current_path(None, has_boost, cast_active);
        let hpf_hz = path.hpf_hz();
        let curve = self
            .db_bounds
            .and_then(|(min, max)| path.curve_with_tuning_and_board(min, max, tuning, max_boost_db, board));
        let analog_ceil = analog_first_line_out_ceil(
            path.is_dac,
            self.line_out_hw_max,
            tuning,
            path.jack_inserted,
            board,
        );
        if v <= 0.0 {
            Self::set_control(&self.card, &self.control, "0%", Some("mute"))?;
            if analog_ceil.is_some() {
                let _ = Self::set_control(
                    &self.card,
                    "Line Out",
                    &ANALOG_FIRST_LINE_OUT_FLOOR.to_string(),
                    None,
                );
            }
            return Ok((0.0, hpf_hz));
        }
        if let Some(curve) = curve {
            if let Some((hw_db, sv_db)) = curve.split_db(v) {
                if let Some(ceil) = analog_ceil {
                    let split = analog_first_split(hw_db, ceil, self.line_out_step_db);
                    let cur_lo = self.read_line_out_step().unwrap_or(ceil);
                    let lo_s = split.line_out_step.to_string();
                    let dac_s = format!("{:.2}dB", split.dac_db);
                    match analog_first_write_order(cur_lo, split.line_out_step) {
                        AnalogFirstWriteOrder::LineOutThenDac => {
                            Self::set_control(&self.card, "Line Out", &lo_s, None)?;
                            Self::set_control(&self.card, &self.control, &dac_s, Some("unmute"))?;
                        }
                        AnalogFirstWriteOrder::DacThenLineOut => {
                            Self::set_control(&self.card, &self.control, &dac_s, Some("unmute"))?;
                            Self::set_control(&self.card, "Line Out", &lo_s, None)?;
                        }
                        AnalogFirstWriteOrder::DacOnly => {
                            Self::set_control(&self.card, &self.control, &dac_s, Some("unmute"))?;
                        }
                    }
                    return Ok((sv_db, hpf_hz));
                }
                Self::set_control(&self.card, &self.control, &format!("{hw_db:.2}dB"), Some("unmute"))?;
                return Ok((sv_db, hpf_hz));
            }
        }
        let level = format!("{}%", (v * 100.0).round() as u32);
        Self::set_control(&self.card, &self.control, &level, Some("unmute"))?;
        Ok((0.0, hpf_hz))
    }
}

/// Direct in-process ALSA hardware mixer via Runtime 1's `libasound.so.2`,
/// avoiding 60–80 ms `amixer` forks for both Settings sliders and hardware volume keys.
#[cfg(target_os = "linux")]
struct AlsaMixer {
    lib: *mut libc::c_void,
    mixer: *mut libc::c_void,
    elem: *mut libc::c_void,
    raw_min: libc::c_long,
    raw_max: libc::c_long,
    db_bounds: Option<(f32, f32)>,
    line_out_elem: Option<*mut libc::c_void>,
    line_out_raw_min: libc::c_long,
    line_out_raw_max: libc::c_long,
    line_out_step_db: f32,
    has_switch: bool,
    control_name: String,
    has_internal_speakers: bool,
    has_playback_mux: bool,
    jack: JackSwitch,
    fn_close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    fn_handle_events: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    fn_get_vol: unsafe extern "C" fn(*mut libc::c_void, libc::c_int, *mut libc::c_long) -> libc::c_int,
    fn_set_vol_all: unsafe extern "C" fn(*mut libc::c_void, libc::c_long) -> libc::c_int,
    fn_get_db: unsafe extern "C" fn(*mut libc::c_void, libc::c_int, *mut libc::c_long) -> libc::c_int,
    fn_set_db_all: unsafe extern "C" fn(*mut libc::c_void, libc::c_long, libc::c_int) -> libc::c_int,
    fn_get_switch: Option<unsafe extern "C" fn(*mut libc::c_void, libc::c_int, *mut libc::c_int) -> libc::c_int>,
    fn_set_switch_all: Option<unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int>,
}

#[cfg(target_os = "linux")]
unsafe impl Send for AlsaMixer {}

#[cfg(target_os = "linux")]
impl Drop for AlsaMixer {
    fn drop(&mut self) {
        unsafe {
            if !self.mixer.is_null() {
                (self.fn_close)(self.mixer);
            }
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl AlsaMixer {
    unsafe fn sym<T>(lib: *mut libc::c_void, name: &str) -> Option<T> {
        let cname = CString::new(name).ok()?;
        let ptr = libc::dlsym(lib, cname.as_ptr());
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&ptr))
        }
    }

    fn detect_onboard(card: &str) -> Option<AlsaMixer> {
        unsafe {
            let lib_name = CString::new("libasound.so.2").ok()?;
            let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let open_res = (|| -> Option<AlsaMixer> {
                type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, libc::c_int) -> libc::c_int;
                type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                type AttachFn = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_char) -> libc::c_int;
                type RegFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, *mut *mut libc::c_void) -> libc::c_int;
                type LoadFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                type FirstFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
                type NextFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
                type NameFn = unsafe extern "C" fn(*mut libc::c_void) -> *const libc::c_char;
                type HasFlagFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                type RangeFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_long, *mut libc::c_long) -> libc::c_int;
                type AskDbFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_long, *mut libc::c_long) -> libc::c_int;

                let fn_open: OpenFn = Self::sym(lib, "snd_mixer_open")?;
                let fn_close: CloseFn = Self::sym(lib, "snd_mixer_close")?;
                let fn_attach: AttachFn = Self::sym(lib, "snd_mixer_attach")?;
                let fn_reg: RegFn = Self::sym(lib, "snd_mixer_selem_register")?;
                let fn_load: LoadFn = Self::sym(lib, "snd_mixer_load")?;
                let fn_handle_events: CloseFn = Self::sym(lib, "snd_mixer_handle_events")?;
                let fn_first: FirstFn = Self::sym(lib, "snd_mixer_first_elem")?;
                let fn_next: NextFn = Self::sym(lib, "snd_mixer_elem_next")?;
                let fn_name: NameFn = Self::sym(lib, "snd_mixer_selem_get_name")?;
                let fn_has_vol: HasFlagFn = Self::sym(lib, "snd_mixer_selem_has_playback_volume")?;
                let fn_has_switch: Option<HasFlagFn> = Self::sym(lib, "snd_mixer_selem_has_playback_switch");
                let fn_vol_range: RangeFn = Self::sym(lib, "snd_mixer_selem_get_playback_volume_range")?;
                let fn_db_range: RangeFn = Self::sym(lib, "snd_mixer_selem_get_playback_dB_range")?;
                let fn_ask_db: Option<AskDbFn> = Self::sym(lib, "snd_mixer_selem_ask_playback_vol_dB");
                let fn_get_vol = Self::sym(lib, "snd_mixer_selem_get_playback_volume")?;
                let fn_set_vol_all = Self::sym(lib, "snd_mixer_selem_set_playback_volume_all")?;
                let fn_get_db = Self::sym(lib, "snd_mixer_selem_get_playback_dB")?;
                let fn_set_db_all = Self::sym(lib, "snd_mixer_selem_set_playback_dB_all")?;
                let fn_get_switch = Self::sym(lib, "snd_mixer_selem_get_playback_switch");
                let fn_set_switch_all = Self::sym(lib, "snd_mixer_selem_set_playback_switch_all");

                let mut mixer: *mut libc::c_void = std::ptr::null_mut();
                if fn_open(&mut mixer, 0) < 0 || mixer.is_null() {
                    return None;
                }
                let dev = CString::new(format!("hw:{card}")).ok()?;
                if fn_attach(mixer, dev.as_ptr()) < 0
                    || fn_reg(mixer, std::ptr::null_mut(), std::ptr::null_mut()) < 0
                    || fn_load(mixer) < 0
                {
                    fn_close(mixer);
                    return None;
                }
                let mut candidates: Vec<(String, *mut libc::c_void)> = Vec::new();
                let mut has_internal_speakers = false;
                let mut has_playback_mux = false;
                let mut cur = fn_first(mixer);
                while !cur.is_null() {
                    let ptr = fn_name(cur);
                    if !ptr.is_null() {
                        if let Ok(name) = CStr::from_ptr(ptr).to_str() {
                            if name == "Internal Speakers" {
                                has_internal_speakers = true;
                            } else if name == "Playback Mux" {
                                has_playback_mux = true;
                            }
                            if fn_has_vol(cur) != 0 {
                                candidates.push((name.to_string(), cur));
                            }
                        }
                    }
                    cur = fn_next(cur);
                }
                let names: Vec<String> = candidates.iter().map(|(n, _)| n.clone()).collect();
                let Some(idx) = select_playback_control(&names) else {
                    fn_close(mixer);
                    return None;
                };
                let (control_name, elem) = (candidates[idx].0.clone(), candidates[idx].1);
                let (mut raw_min, mut raw_max) = (0 as libc::c_long, 0 as libc::c_long);
                if fn_vol_range(elem, &mut raw_min, &mut raw_max) < 0 || raw_max <= raw_min {
                    fn_close(mixer);
                    return None;
                }
                let (mut db_min, mut db_max) = (0 as libc::c_long, 0 as libc::c_long);
                let db_bounds = if fn_db_range(elem, &mut db_min, &mut db_max) == 0 {
                    Some((db_min as f32 / 100.0, db_max as f32 / 100.0))
                } else {
                    None
                };
                let mut line_out_elem = None;
                let mut line_out_raw_min = 0 as libc::c_long;
                let mut line_out_raw_max = 0 as libc::c_long;
                let mut line_out_step_db = DEFAULT_LINE_OUT_STEP_DB;
                if let Some((_, lo_ptr)) = candidates.iter().find(|(n, _)| n == "Line Out") {
                    let (mut lmin, mut lmax) = (0 as libc::c_long, 0 as libc::c_long);
                    if fn_vol_range(*lo_ptr, &mut lmin, &mut lmax) == 0 && lmax > lmin {
                        line_out_elem = Some(*lo_ptr);
                        line_out_raw_min = lmin;
                        line_out_raw_max = lmax;
                        if let Some(ask_db) = fn_ask_db {
                            line_out_step_db = compute_line_out_step_db(lmin as i64, lmax as i64, |raw| {
                                let mut cb: libc::c_long = 0;
                                (ask_db(*lo_ptr, raw as libc::c_long, &mut cb) == 0).then_some(cb as i64)
                            });
                        } else {
                            let (mut ldmin, mut ldmax) = (0 as libc::c_long, 0 as libc::c_long);
                            if fn_db_range(*lo_ptr, &mut ldmin, &mut ldmax) == 0
                                && (ldmin as i64) > ALSA_TLV_DB_GAIN_MUTE
                                && ldmax > ldmin
                            {
                                let s = (ldmax - ldmin) as f32 / (100.0 * (lmax - lmin) as f32);
                                if s.is_finite() && s > 0.0 {
                                    line_out_step_db = s;
                                }
                            }
                        }
                    }
                }
                let has_switch = fn_has_switch.is_some_and(|f| f(elem) != 0);
                Some(AlsaMixer {
                    lib,
                    mixer,
                    elem,
                    raw_min,
                    raw_max,
                    db_bounds,
                    line_out_elem,
                    line_out_raw_min,
                    line_out_raw_max,
                    line_out_step_db,
                    has_switch,
                    control_name,
                    has_internal_speakers,
                    has_playback_mux,
                    jack: JackSwitch::default(),
                    fn_close,
                    fn_handle_events,
                    fn_get_vol,
                    fn_set_vol_all,
                    fn_get_db,
                    fn_set_db_all,
                    fn_get_switch,
                    fn_set_switch_all,
                })
            })();
            if open_res.is_none() {
                libc::dlclose(lib);
            }
            open_res
        }
    }

    fn current_path(
        &mut self,
        jack_override: Option<bool>,
        has_boost: bool,
        cast_active: bool,
    ) -> OnboardPath {
        OnboardPath {
            is_dac: self.control_name == "DAC",
            has_internal_speakers: self.has_internal_speakers,
            has_playback_mux: self.has_playback_mux,
            jack_inserted: jack_override.unwrap_or_else(|| self.jack.headphones_inserted()),
            cast_active,
            has_boost_control: has_boost,
        }
    }

    fn read_level(
        &mut self,
        jack_override: Option<bool>,
        has_boost: bool,
        cast_active: bool,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
        read_boost_db: impl FnOnce() -> f32,
    ) -> Option<f32> {
        let path = self.current_path(jack_override, has_boost, cast_active);
        let curve = self
            .db_bounds
            .and_then(|(min, max)| path.curve_with_tuning_and_board(min, max, tuning, max_boost_db, board));
        unsafe {
            let _ = (self.fn_handle_events)(self.mixer);
            if self.has_switch {
                if let Some(get_sw) = self.fn_get_switch {
                    let mut sw: libc::c_int = 1;
                    if get_sw(self.elem, 0, &mut sw) == 0 && sw == 0 {
                        return Some(0.0);
                    }
                }
            }
            let mut raw: libc::c_long = 0;
            if (self.fn_get_vol)(self.elem, 0, &mut raw) < 0 {
                return None;
            }
            if raw <= self.raw_min {
                return Some(0.0);
            }
            if let Some(curve) = curve {
                let mut centi_db: libc::c_long = 0;
                if (self.fn_get_db)(self.elem, 0, &mut centi_db) == 0 {
                    let mut hw_db = centi_db as f32 / 100.0;
                    if let (Some(lo_elem), Some(ceil)) = (
                        self.line_out_elem,
                        analog_first_line_out_ceil(
                            path.is_dac,
                            self.line_out_elem.map(|_| self.line_out_raw_max as i64),
                            tuning,
                            path.jack_inserted,
                            board,
                        ),
                    ) {
                        let mut lo_raw: libc::c_long = 0;
                        if (self.fn_get_vol)(lo_elem, 0, &mut lo_raw) == 0 {
                            let lo_step = lo_raw.clamp(0, libc::c_long::from(u8::MAX)) as u8;
                            hw_db = analog_first_total_db(hw_db, lo_step, ceil, self.line_out_step_db);
                        }
                    }
                    let boost = if curve.boost > 0.0 && hw_db >= curve.top - 0.5 {
                        read_boost_db().clamp(0.0, curve.boost)
                    } else {
                        0.0
                    };
                    return Some(curve.level(hw_db + boost));
                }
            }
            Some(((raw - self.raw_min) as f32 / (self.raw_max - self.raw_min) as f32).clamp(0.0, 1.0))
        }
    }

    fn write_level(
        &mut self,
        value: f32,
        has_boost: bool,
        cast_active: bool,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
    ) -> Result<(f32, f32), String> {
        let path = self.current_path(None, has_boost, cast_active);
        let hpf_hz = path.hpf_hz();
        let curve = self
            .db_bounds
            .and_then(|(min, max)| path.curve_with_tuning_and_board(min, max, tuning, max_boost_db, board));
        let analog_ceil = analog_first_line_out_ceil(
            path.is_dac,
            self.line_out_elem.map(|_| self.line_out_raw_max as i64),
            tuning,
            path.jack_inserted,
            board,
        );
        unsafe {
            let v = value.clamp(0.0, 1.0);
            if v <= 0.0 {
                if self.has_switch {
                    if let Some(set_sw) = self.fn_set_switch_all {
                        let _ = set_sw(self.elem, 0);
                    }
                }
                let rc = (self.fn_set_vol_all)(self.elem, self.raw_min);
                if let (Some(lo_elem), Some(_)) = (self.line_out_elem, analog_ceil) {
                    let floor = libc::c_long::from(ANALOG_FIRST_LINE_OUT_FLOOR)
                        .clamp(self.line_out_raw_min, self.line_out_raw_max);
                    let _ = (self.fn_set_vol_all)(lo_elem, floor);
                }
                return if rc == 0 {
                    Ok((0.0, hpf_hz))
                } else {
                    Err(format!("alsa volume mute failed ({rc})"))
                };
            }
            if self.has_switch {
                if let Some(set_sw) = self.fn_set_switch_all {
                    let _ = set_sw(self.elem, 1);
                }
            }
            if let Some(curve) = curve {
                if let Some((hw_db, sv_db)) = curve.split_db(v) {
                    if let (Some(lo_elem), Some(ceil)) = (self.line_out_elem, analog_ceil) {
                        let _ = (self.fn_handle_events)(self.mixer);
                        let mut cur_lo_raw: libc::c_long = libc::c_long::from(ceil);
                        let _ = (self.fn_get_vol)(lo_elem, 0, &mut cur_lo_raw);
                        let cur_lo = cur_lo_raw.clamp(0, libc::c_long::from(u8::MAX)) as u8;
                        let split = analog_first_split(hw_db, ceil, self.line_out_step_db);
                        let lo_target = libc::c_long::from(split.line_out_step)
                            .clamp(self.line_out_raw_min, self.line_out_raw_max);
                        let dac_centi_db = (split.dac_db * 100.0).round() as libc::c_long;
                        let rc = match analog_first_write_order(cur_lo, split.line_out_step) {
                            AnalogFirstWriteOrder::LineOutThenDac => {
                                let rc_lo = (self.fn_set_vol_all)(lo_elem, lo_target);
                                if rc_lo != 0 {
                                    rc_lo
                                } else {
                                    (self.fn_set_db_all)(self.elem, dac_centi_db, 0)
                                }
                            }
                            AnalogFirstWriteOrder::DacThenLineOut => {
                                let rc_dac = (self.fn_set_db_all)(self.elem, dac_centi_db, 0);
                                if rc_dac != 0 {
                                    rc_dac
                                } else {
                                    (self.fn_set_vol_all)(lo_elem, lo_target)
                                }
                            }
                            AnalogFirstWriteOrder::DacOnly => {
                                (self.fn_set_db_all)(self.elem, dac_centi_db, 0)
                            }
                        };
                        if rc == 0 {
                            return Ok((sv_db, hpf_hz));
                        }
                    } else {
                        let centi_db = (hw_db * 100.0).round() as libc::c_long;
                        let rc = (self.fn_set_db_all)(self.elem, centi_db, 0);
                        if rc == 0 {
                            return Ok((sv_db, hpf_hz));
                        }
                    }
                }
            }
            let raw = self.raw_min + (((self.raw_max - self.raw_min) as f32) * v).round() as libc::c_long;
            let rc = (self.fn_set_vol_all)(self.elem, raw.clamp(self.raw_min, self.raw_max));
            if rc == 0 { Ok((0.0, hpf_hz)) } else { Err(format!("alsa volume set failed ({rc})")) }
        }
    }
}

#[cfg(target_os = "linux")]
enum HardwareMixer {
    Direct(AlsaMixer),
    Cli(Amixer),
}

#[cfg(target_os = "linux")]
impl HardwareMixer {
    fn detect_onboard() -> Result<(u32, HardwareMixer), AudioMissing> {
        let cards = fs::read_to_string(Path::new("/proc/asound/cards")).unwrap_or_default();
        let cards = cards.trim();
        if cards.is_empty() || cards.contains("no soundcards") {
            return Err(AudioMissing::NoHardware);
        }
        let card = crate::usb_audio::onboard_card();
        let card_s = card.to_string();
        if let Some(direct) = AlsaMixer::detect_onboard(&card_s) {
            return Ok((card, HardwareMixer::Direct(direct)));
        }
        Amixer::detect_onboard(&card_s).map(|m| (card, HardwareMixer::Cli(m)))
    }

    fn read_level(
        &mut self,
        jack_override: Option<bool>,
        has_boost: bool,
        cast_active: bool,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
        read_boost_db: impl FnOnce() -> f32,
    ) -> Option<f32> {
        match self {
            HardwareMixer::Direct(m) => {
                m.read_level(jack_override, has_boost, cast_active, tuning, max_boost_db, board, read_boost_db)
            }
            HardwareMixer::Cli(m) => {
                m.read_level(jack_override, has_boost, cast_active, tuning, max_boost_db, board, read_boost_db)
            }
        }
    }

    fn write_level(
        &mut self,
        value: f32,
        has_boost: bool,
        cast_active: bool,
        tuning: crate::audio_tuning::AudioTuning,
        max_boost_db: f32,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
    ) -> Result<(f32, f32), String> {
        match self {
            HardwareMixer::Direct(m) => m.write_level(value, has_boost, cast_active, tuning, max_boost_db, board),
            HardwareMixer::Cli(m) => m.write_level(value, has_boost, cast_active, tuning, max_boost_db, board),
        }
    }

    fn uses_analog_first_line_out(
        &self,
        tuning: crate::audio_tuning::AudioTuning,
        headphones: bool,
        board: Option<crate::audio_tuning::BoardAudioConfig>,
    ) -> bool {
        let (is_dac, line_out_hw_max) = match self {
            HardwareMixer::Direct(m) => (
                m.control_name == "DAC",
                m.line_out_elem.map(|_| m.line_out_raw_max as i64),
            ),
            HardwareMixer::Cli(m) => (m.control == "DAC", m.line_out_hw_max),
        };
        analog_first_line_out_ceil(is_dac, line_out_hw_max, tuning, headphones, board).is_some()
    }

    fn headphones_inserted(&mut self) -> bool {
        match self {
            HardwareMixer::Direct(m) => m.jack.headphones_inserted(),
            HardwareMixer::Cli(m) => m.jack.headphones_inserted(),
        }
    }
}

/// Directly sets the onboard ALSA hardware mixer + PipeWire `gizlet_boost`
/// volume (ignoring active USB or Bluetooth sinks), used for once-per-boot
/// restoration.
pub fn set_onboard_volume(value: f32) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let mut vol = AudioVolume::detect()
            .map_err(|missing| format!("onboard audio mixer unavailable: {missing:?}"))?;
        vol.set_onboard(value.clamp(0.0, 1.0))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = value;
        Err("onboard audio mixer unavailable".into())
    }
}

#[cfg(target_os = "linux")]
fn query_onboard_boost_db() -> f32 {
    crate::pipewire::query_graph()
        .ok()
        .and_then(|g| g.onboard_boost_sink()?.boost_gain_db)
        .unwrap_or(0.0)
}

/// Output volume that follows PipeWire's active default sink:
/// - Bluetooth A2DP / USB Audio sink → PipeWire `channelVolumes` + `mute`
///   via [`crate::pipewire::linux::PwManager`] (cubic perceptual curve).
/// - Onboard speaker / headphones (or Cast) → ALSA hardware `Master`/`DAC`
///   + PipeWire LADSPA `gizlet_boost:gain_db`, keeping onboard PipeWire nodes
///   at digital unity `1.0`.
#[cfg(target_os = "linux")]
pub struct AudioVolume {
    onboard: Option<(u32, HardwareMixer)>,
    pw: Option<crate::pipewire::linux::PwManager>,
    unity_applied: crate::pipewire::OnboardNodes,
    tuning: crate::audio_tuning::AudioTuning,
    max_boost_db: f32,
    board_audio: Option<crate::audio_tuning::BoardAudioConfig>,
}

#[cfg(target_os = "linux")]
impl AudioVolume {
    pub fn detect() -> Result<AudioVolume, AudioMissing> {
        let onboard = HardwareMixer::detect_onboard();
        let mut pw = crate::pipewire::linux::PwManager::connect("gizlet-volume").ok();
        let unity_applied = pw.as_mut().map_or_else(Default::default, |mgr| {
            let applied = mgr.ensure_onboard_unity(false);
            if applied.hw_id.is_some() {
                mgr.ensure_onboard_route_unity();
            }
            applied
        });
        let tuning = crate::audio_tuning::AudioTuning::load(&gizlet_base::paths::prefix());
        let max_boost_db = crate::pipewire::probe_boost_max_db();
        let board_audio = crate::audio_tuning::BoardAudioConfig::current();
        match onboard {
            Ok(hw) => Ok(AudioVolume {
                onboard: Some(hw),
                pw,
                unity_applied,
                tuning,
                max_boost_db,
                board_audio,
            }),
            Err(missing) => {
                if pw.as_ref().is_some_and(|m| m.has_external_sink()) {
                    Ok(AudioVolume {
                        onboard: None,
                        pw,
                        unity_applied,
                        tuning,
                        max_boost_db,
                        board_audio,
                    })
                } else {
                    Err(missing)
                }
            }
        }
    }

    /// Updates cached speaker tuning in memory without rewriting hardware.
    pub fn set_tuning(&mut self, tuning: crate::audio_tuning::AudioTuning) {
        self.tuning = tuning;
    }

    /// Applies the active onboard `Line Out` level for `headphones` (restoring
    /// full scale when headphones are inserted).
    pub fn sync_line_out(&mut self, headphones: bool) -> bool {
        let _ = self.onboard_mixer_mut();
        let Some((card, _)) = self.onboard.as_ref() else {
            return false;
        };
        crate::audio_tuning::apply_onboard_line_out(
            *card,
            self.tuning,
            headphones,
            self.board_audio.as_ref(),
        )
        .is_ok()
    }

    /// Applies a board-declared separate `Headphone` analog stage default
    /// (e.g. Allwinner A133 `HPOUT` = `7` / `0 dB`).
    pub fn sync_headphone(&mut self) -> bool {
        let _ = self.onboard_mixer_mut();
        let Some((card, _)) = self.onboard.as_ref() else {
            return false;
        };
        crate::audio_tuning::apply_onboard_headphone(*card, self.board_audio.as_ref())
            .is_ok_and(|done| done)
    }

    /// Applies updated speaker tuning immediately while preserving the current
    /// logical onboard volume slider percentage.
    pub fn apply_tuning(&mut self, tuning: crate::audio_tuning::AudioTuning) -> Result<(), String> {
        self.apply_tuning_at(tuning, None)
    }

    /// Applies updated speaker tuning immediately, driving the onboard path to
    /// `logical_level` when supplied (e.g. captured prior to entering Audio
    /// Diagnostics so restoring entry-time hardware levels cannot skew the
    /// logical slider under the new curve), or preserving the active level.
    pub fn apply_tuning_at(
        &mut self,
        tuning: crate::audio_tuning::AudioTuning,
        logical_level: Option<f32>,
    ) -> Result<(), String> {
        let external = self.ensure_pw().is_some_and(|m| m.has_external_sink());
        let headphones = self
            .onboard_mixer_mut()
            .is_some_and(HardwareMixer::headphones_inserted);
        let prev_level = if !external && self.onboard.is_some() {
            if let Some(explicit) = logical_level.filter(|v| v.is_finite()) {
                Some(explicit.clamp(0.0, 1.0))
            } else {
                let live = self.read_onboard_for_jack(headphones);
                let stored = crate::device_levels::AudioVolumeStore::load(&gizlet_base::paths::prefix())
                    .onboard_for(headphones)
                    .map(crate::device_levels::SavedVolume::effective_level);
                // Snap to the persisted level only when it matches the live mixer
                // within half of a 5% volume step: avoids cumulative quantization
                // drift across repeated tuning changes without reverting a recent,
                // not-yet-flushed `SetVolume` or hardware volume-key adjustment.
                match (live, stored) {
                    (Some(l), Some(s)) if (l - s).abs() <= 0.025 => Some(s),
                    (Some(l), _) => Some(l),
                    (None, s) => s,
                }
            }
        } else {
            None
        };
        self.tuning = tuning;
        let analog_first_reapplies = prev_level.is_some()
            && self.onboard.as_ref().is_some_and(|(_, m)| {
                m.uses_analog_first_line_out(tuning, headphones, self.board_audio)
            });
        if !analog_first_reapplies {
            if let Some((card, _)) = self.onboard.as_ref() {
                let card = *card;
                crate::audio_tuning::apply_onboard_line_out(
                    card,
                    tuning,
                    headphones,
                    self.board_audio.as_ref(),
                )?;
            }
        }
        if let Some(level) = prev_level {
            self.set_onboard(level)?;
        }
        Ok(())
    }

    /// Whether onboard volume uses analog-first `Line Out` + `DAC` splitting
    /// for the current tuning and jack state.
    pub fn uses_analog_first_line_out(&self, headphones: bool) -> bool {
        self.onboard.as_ref().is_some_and(|(_, m)| {
            m.uses_analog_first_line_out(self.tuning, headphones, self.board_audio)
        })
    }

    fn reconnect_pw_if_needed(&mut self) {
        let disconnected = self.pw.as_ref().is_none_or(|m| m.is_disconnected());
        if disconnected {
            self.pw = crate::pipewire::linux::PwManager::connect("gizlet-volume").ok();
            self.unity_applied = Default::default();
        }
    }

    fn ensure_pw(&mut self) -> Option<&mut crate::pipewire::linux::PwManager> {
        self.reconnect_pw_if_needed();
        self.pw.as_mut()
    }

    /// Reconciles the PipeWire manager connection and ensures onboard PipeWire
    /// nodes stay at digital unity (`1.0`), re-applying whenever `gizlet_hw_onboard`
    /// or `gizlet_onboard_sink` first appears or is recreated with a new node ID.
    pub fn sync_target(&mut self) {
        self.reconnect_pw_if_needed();
        if let Some(mgr) = self.pw.as_mut() {
            let current = mgr.onboard_nodes();
            if current.needs_unity(self.unity_applied) {
                let hw_new = current.hw_id.is_some() && current.hw_id != self.unity_applied.hw_id;
                self.unity_applied = mgr.ensure_onboard_unity(false);
                if hw_new {
                    mgr.ensure_onboard_route_unity();
                }
            }
        }
    }

    /// Forces onboard PipeWire nodes (`gizlet_hw_onboard`, `gizlet_onboard_sink`)
    /// and the onboard ALSA device route to digital unity (`1.0`), clearing
    /// WirePlumber's default first-boot route volume.
    pub fn ensure_onboard_unity(&mut self) {
        if let Some(mgr) = self.ensure_pw() {
            let applied = mgr.ensure_onboard_unity(false);
            if applied.hw_id.is_some() {
                mgr.ensure_onboard_route_unity();
            }
            self.unity_applied = applied;
        }
    }

    fn onboard_flags(&mut self) -> (bool, bool) {
        let (has_boost, has_cast_sink) = match self.ensure_pw() {
            Some(mgr) => (mgr.has_onboard_boost(), mgr.has_cast_sink()),
            None => (false, false),
        };
        let cast_active = has_cast_sink || crate::cast_status::active_audio_device(&gizlet_base::paths::prefix()).is_some();
        (has_boost, cast_active)
    }

    fn onboard_mixer_mut(&mut self) -> Option<&mut HardwareMixer> {
        let card = crate::usb_audio::onboard_card();
        let needs_refresh = match self.onboard.as_ref() {
            Some((c, _)) if *c == card => false,
            _ => true,
        };
        if needs_refresh {
            self.onboard = HardwareMixer::detect_onboard().ok();
        }
        self.onboard.as_mut().map(|(_, m)| m)
    }

    /// Reads the live onboard mixer level interpreted under the given `headphones`
    /// jack state (`false` = speaker curve with boost/SPK headroom, `true` =
    /// headphone curve), independent of any active USB/Bluetooth sink.
    pub fn read_onboard_for_jack(&mut self, headphones: bool) -> Option<f32> {
        let (has_boost, cast_active) = self.onboard_flags();
        let tuning = self.tuning;
        let max_boost = self.max_boost_db;
        let board = self.board_audio;
        self.onboard_mixer_mut()?.read_level(
            Some(headphones),
            has_boost,
            cast_active,
            tuning,
            max_boost,
            board,
            query_onboard_boost_db,
        )
    }

    /// Sets the onboard hardware + PipeWire `gizlet_boost:gain_db` and
    /// `gizlet_boost:hpf_hz` directly according to the current onboard jack state.
    pub fn set_onboard(&mut self, value: f32) -> Result<(), String> {
        let v = value.clamp(0.0, 1.0);
        let (has_boost, cast_active) = self.onboard_flags();
        let tuning = self.tuning;
        let max_boost = self.max_boost_db;
        let board = self.board_audio;
        let (sv_db, hpf_hz) = match self.onboard_mixer_mut() {
            Some(hw) => hw.write_level(v, has_boost, cast_active, tuning, max_boost, board)?,
            None => return Err("no onboard audio mixer".into()),
        };
        if let Some(mgr) = self.ensure_pw() {
            if has_boost {
                let _ = mgr.set_onboard_boost_gain_db(sv_db);
                let _ = mgr.set_onboard_boost_hpf_hz(hpf_hz);
            }
            self.unity_applied = mgr.ensure_onboard_unity(v <= 0.0);
        }
        Ok(())
    }

    /// Clears PipeWire's `gizlet_boost:gain_db` back to `0.0 dB` and bypasses
    /// `gizlet_boost:hpf_hz` (`0.0 Hz`) for headphones / Cast.
    pub fn reset_onboard_boost(&mut self) {
        if let Some(mgr) = self.ensure_pw() {
            let _ = mgr.set_onboard_boost_gain_db(0.0);
            let _ = mgr.set_onboard_boost_hpf_hz(crate::pipewire::HPF_BYPASS_HZ);
        }
    }

    /// Sets a PipeWire sink's perceptual slider volume (`0.0..=1.0`, cubic curve),
    /// preferring Device `SPA_PARAM_Route` (`save = true`) so Bluetooth AVRCP
    /// absolute volume and WirePlumber route persistence stay synchronized.
    pub fn set_pipewire_sink_volume(
        &mut self,
        sink: &crate::pipewire::SinkInfo,
        level: f32,
    ) -> Result<(), String> {
        let v = level.clamp(0.0, 1.0);
        let linear = crate::pipewire::slider_to_pw_linear(v);
        let mgr = self.ensure_pw().ok_or_else(|| "PipeWire manager unavailable".to_string())?;
        mgr.set_sink_volume_mute(sink, linear, v <= 0.0)
    }

    /// Sets a PipeWire sink's perceptual slider volume (`0.0..=1.0`, cubic curve)
    /// using Device `SPA_PARAM_Route` (`save = true`) when `route` is supplied,
    /// falling back to Node `SPA_PARAM_Props`.
    pub fn set_pipewire_route_or_node_level(
        &mut self,
        node_id: u32,
        route: Option<crate::pipewire::RouteTarget>,
        channels: usize,
        level: f32,
    ) -> Result<(), String> {
        let v = level.clamp(0.0, 1.0);
        let linear = crate::pipewire::slider_to_pw_linear(v);
        let mgr = self.ensure_pw().ok_or_else(|| "PipeWire manager unavailable".to_string())?;
        if let Some(rt) = route {
            if mgr
                .set_device_route_volume_mute(rt, channels, linear, v <= 0.0, true)
                .is_ok()
            {
                return Ok(());
            }
        }
        mgr.set_node_volume_mute(node_id, channels, linear, v <= 0.0)
    }

    /// Sets a PipeWire node's perceptual slider volume (`0.0..=1.0`, cubic curve).
    pub fn set_pipewire_sink_level(&mut self, node_id: u32, channels: usize, level: f32) -> Result<(), String> {
        self.set_pipewire_route_or_node_level(node_id, None, channels, level)
    }
}

#[cfg(target_os = "linux")]
impl VolumeLevel for AudioVolume {
    fn get(&mut self) -> Option<f32> {
        let external = self.ensure_pw().is_some_and(|m| m.has_external_sink());
        if external {
            if let Ok(graph) = crate::pipewire::query_graph() {
                if let Some(sink) = graph.default_sink() {
                    if matches!(
                        sink.kind,
                        crate::pipewire::SinkKind::Bluetooth { .. }
                            | crate::pipewire::SinkKind::Usb { .. }
                    ) {
                        return sink.slider_level();
                    }
                }
            }
        }
        let (has_boost, cast_active) = self.onboard_flags();
        let tuning = self.tuning;
        let max_boost = self.max_boost_db;
        let board = self.board_audio;
        self.onboard_mixer_mut()?.read_level(
            None,
            has_boost,
            cast_active,
            tuning,
            max_boost,
            board,
            query_onboard_boost_db,
        )
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        let v = value.clamp(0.0, 1.0);
        let external = self.ensure_pw().is_some_and(|m| m.has_external_sink());
        if external {
            if let Ok(graph) = crate::pipewire::query_graph() {
                if let Some(sink) = graph.default_sink() {
                    if matches!(
                        sink.kind,
                        crate::pipewire::SinkKind::Bluetooth { .. }
                            | crate::pipewire::SinkKind::Usb { .. }
                    ) {
                        return self.set_pipewire_sink_volume(sink, v);
                    }
                }
            }
        }
        self.set_onboard(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_the_volume_along_decibels() {
        let out = "  Limits: Playback 0 - 255\n  Front Left: Playback 178 [70%] [-28.69dB] Capture 178 [70%] [-28.69dB]\n";
        assert_eq!(bracket(out, "%]"), Some(70.0));
        assert_eq!(bracket(out, "dB]"), Some(-28.69));
        assert_eq!(bracket("Front Left: Playback 3 [5%]", "dB]"), None);
        assert!(!amixer_playback_muted(out));
        assert!(amixer_playback_muted("  Front Left: Playback 120 [80%] [-6.00dB] [off]\n"));

        let r36s = "numid=2,iface=MIXER,name='Master Playback Volume'\n  ; type=INTEGER,access=rw---R--,values=2,min=0,max=255,step=0\n  : values=178,178\n  | dBminmax-min=-95.00dB,max=0.00dB\n";
        assert_eq!(db_range(r36s), Some((-95.0, 0.0)));
        let scale = "  ; type=INTEGER,access=rw---R--,values=2,min=0,max=63,step=0\n  | dBscale-min=-46.50dB,step=0.75dB,mute=1\n";
        assert_eq!(db_range(scale), Some((-46.5, 0.75)));
        assert_eq!(db_range("  ; type=INTEGER,access=rw------,values=2,min=0,max=31,step=0\n"), None);

        // Direct RK817 Class-D SPK curve reserves 4 dB headroom over a deep 48 dB span.
        let curve = Curve::new(-95.0, 0.0).unwrap();
        assert_eq!(curve, Curve { top: -4.0, span: 48.0, boost: 0.0 });
        assert_eq!(curve.db(0.0), None);
        assert!((curve.db(1.0).unwrap() - (-4.0)).abs() < 1e-4);
        assert!((curve.db(0.5).unwrap() - (-22.0)).abs() < 1e-4);
        assert!((curve.level(-4.0) - 1.0).abs() < 1e-4);
        assert!((curve.level(0.0) - 1.0).abs() < 1e-4);
        assert!((curve.level(-22.0) - 0.5).abs() < 1e-4);
        assert_eq!(curve.level(-52.0), 0.0);
        assert_eq!(curve.level(-95.0), 0.0);

        // 5% bedtime step on 0 dB headroom headphones sits at -45.0 dB.
        let hp_curve = Curve::new_with_headroom(-95.62, -1.12, 0.0).unwrap();
        assert!((hp_curve.db(0.05).unwrap() - (-46.12)).abs() < 1e-3);

        assert_eq!(Curve::new(-12.0, 0.0), None);
        assert_eq!(
            Curve::new(-24.0, 0.0),
            Some(Curve { top: -4.0, span: 20.0, boost: 0.0 })
        );

        assert_eq!(effective_headroom_db("Master", Curve::HEADROOM_DB), Curve::HEADROOM_DB);
        assert_eq!(effective_headroom_db("DAC", Curve::HEADROOM_DB), 0.0);
        let dac_curve = Curve::new_with_headroom(-73.08, 0.0, effective_headroom_db("DAC", Curve::HEADROOM_DB)).unwrap();
        assert_eq!(dac_curve, Curve { top: 0.0, span: 48.0, boost: 0.0 });
        assert!((dac_curve.db(1.0).unwrap() - 0.0).abs() < 1e-4);
        assert!((dac_curve.db(0.05).unwrap() - (-45.0)).abs() < 1e-4);
    }

    #[test]
    fn onboard_path_chooses_headroom_boost_and_gain_staging_per_board() {
        let max2_spk = OnboardPath {
            is_dac: false,
            has_internal_speakers: true,
            has_playback_mux: true,
            jack_inserted: false,
            cast_active: false,
            has_boost_control: true,
        };
        assert_eq!(max2_spk.headroom_db(), 0.0);
        assert_eq!(max2_spk.boost_db(), Curve::SPEAKER_BOOST_DB);
        assert_eq!(max2_spk.hpf_hz(), crate::pipewire::SPEAKER_HPF_HZ);
        let c_max2 = max2_spk.curve(-95.0, 0.0).unwrap();
        assert_eq!(c_max2, Curve { top: 0.0, span: 48.0, boost: 4.0 });
        assert_eq!(c_max2.split_db(1.0), Some((0.0, 4.0)));
        let (hw75, sv75) = c_max2.split_db(0.75).unwrap();
        assert!(hw75 < 0.0 && sv75 == 0.0, "expected unity boost at 75%, got ({hw75}, {sv75})");

        let max2_hp = OnboardPath { jack_inserted: true, ..max2_spk };
        assert_eq!(max2_hp.headroom_db(), 0.0);
        assert_eq!(max2_hp.boost_db(), 0.0);
        assert_eq!(max2_hp.hpf_hz(), crate::pipewire::HPF_BYPASS_HZ);

        let v30_spk = OnboardPath {
            is_dac: false,
            has_internal_speakers: false,
            has_playback_mux: true,
            jack_inserted: false,
            cast_active: false,
            has_boost_control: true,
        };
        assert_eq!(v30_spk.headroom_db(), Curve::HEADROOM_DB);
        assert_eq!(v30_spk.boost_db(), Curve::SPEAKER_BOOST_DB);
        assert_eq!(v30_spk.hpf_hz(), crate::pipewire::SPEAKER_HPF_HZ);
        let c_v30 = v30_spk.curve(-95.0, 0.0).unwrap();
        assert_eq!(c_v30.split_db(1.0), Some((-4.0, 4.0)));

        let cast_spk = OnboardPath { cast_active: true, ..max2_spk };
        assert_eq!(cast_spk.boost_db(), 0.0);
        assert_eq!(cast_spk.hpf_hz(), crate::pipewire::HPF_BYPASS_HZ);

        // User tuning adjusts speaker boost (capped to installed plugin max) and
        // RK817 headroom while leaving headphones, Cast, and DAC headroom intact.
        let boosted = crate::audio_tuning::AudioTuning {
            version: 1,
            speaker_boost_max_db: Some(12),
            speaker_headroom_db: Some(0),
            line_out_level: None,
        };
        assert_eq!(v30_spk.headroom_db_with(boosted), 0.0);
        assert_eq!(v30_spk.boost_db_with(boosted, 12.0), 12.0);
        assert_eq!(v30_spk.boost_db_with(boosted, 8.0), 8.0);
        let v30_hp = OnboardPath { jack_inserted: true, ..v30_spk };
        assert_eq!(v30_hp.headroom_db_with(boosted), 0.0);
        assert_eq!(v30_hp.boost_db_with(boosted, 12.0), 0.0);
        assert_eq!(cast_spk.boost_db_with(boosted, 12.0), 0.0);

        let h700_dac = OnboardPath {
            is_dac: true,
            has_internal_speakers: false,
            has_playback_mux: false,
            jack_inserted: false,
            cast_active: false,
            has_boost_control: true,
        };
        let trimmed = crate::audio_tuning::AudioTuning {
            version: 1,
            speaker_boost_max_db: Some(0),
            speaker_headroom_db: Some(6),
            line_out_level: Some(28),
        };
        assert_eq!(h700_dac.headroom_db_with(trimmed), 0.0);
        assert_eq!(h700_dac.boost_db_with(trimmed, 12.0), 0.0);

        // Board DT limits override defaults and cap user tuning on speakers,
        // while headphones and Cast still bypass to 0 dB.
        let board_capped = crate::audio_tuning::BoardAudioConfig {
            speaker_boost_default_db: Some(4),
            speaker_boost_max_db: Some(6),
            speaker_headroom_default_db: Some(4),
            speaker_headroom_min_db: Some(2),
            ..crate::audio_tuning::BoardAudioConfig::default()
        };
        assert_eq!(
            v30_spk.headroom_db_with_board(crate::audio_tuning::AudioTuning::default(), Some(board_capped)),
            4.0
        );
        assert_eq!(
            v30_spk.headroom_db_with_board(boosted, Some(board_capped)),
            2.0
        );
        assert_eq!(
            v30_spk.boost_db_with_board(crate::audio_tuning::AudioTuning::default(), 12.0, Some(board_capped)),
            4.0
        );
        assert_eq!(
            v30_spk.boost_db_with_board(boosted, 12.0, Some(board_capped)),
            6.0
        );
        assert_eq!(v30_hp.headroom_db_with_board(boosted, Some(board_capped)), 0.0);
        assert_eq!(v30_hp.boost_db_with_board(boosted, 12.0, Some(board_capped)), 0.0);
    }

    #[test]
    fn chooses_best_playback_control_and_ignores_capture_sidetone() {
        let rk817 = vec!["Playback Mux".into(), "Master".into(), "Mic".into()];
        assert_eq!(select_playback_control(&rk817), Some(1));

        let a133 = vec!["Headphone".into(), "Line Out".into(), "DAC".into(), "Mic".into()];
        assert_eq!(select_playback_control(&a133), Some(2));

        let scontents = "\
Simple mixer control 'Master',0
  Capabilities: pvolume pswitch
Simple mixer control 'Playback Mux',0
  Capabilities: enum
Simple mixer control 'Internal Speakers',0
  Capabilities: pswitch
Simple mixer control 'Mic',0
  Capabilities: cvolume
";
        assert_eq!(parse_scontents_onboard_flags(scontents), (true, true));
        assert_eq!(parse_amixer_playback_volume_controls(scontents), vec!["Master"]);
    }

    #[test]
    fn h700_analog_first_split_reduces_noise_floor_monotonically_and_roundtrips() {
        let h700_board = crate::audio_tuning::BoardAudioConfig {
            line_out_min: Some(16),
            line_out_default: Some(28),
            line_out_stock_max: Some(28),
            line_out_max: Some(31),
            line_out_headphone: Some(31),
            ..crate::audio_tuning::BoardAudioConfig::default()
        };
        let tuning = crate::audio_tuning::AudioTuning::default();

        // Headphones use 31 ceiling; speakers use board default 28 ceiling.
        assert_eq!(analog_first_line_out_ceil(true, Some(31), tuning, true, Some(h700_board)), Some(31));
        assert_eq!(analog_first_line_out_ceil(true, Some(31), tuning, false, Some(h700_board)), Some(28));
        // A133 Brick Pro omits line-out-* -> analog-first Line Out disabled (uses smooth DAC).
        let a133_board = crate::audio_tuning::BoardAudioConfig {
            headphone_default: Some(7),
            ..crate::audio_tuning::BoardAudioConfig::default()
        };
        assert_eq!(analog_first_line_out_ceil(true, Some(31), tuning, true, Some(a133_board)), None);
        assert_eq!(analog_first_line_out_ceil(false, Some(31), tuning, true, Some(h700_board)), None);

        // Verify split + roundtrip across the entire 48 dB headphone curve.
        let hp_curve = Curve::new_with_headroom(-73.08, 0.0, 0.0).unwrap();
        for pct in [5, 10, 25, 50, 60, 75, 100] {
            let v = pct as f32 / 100.0;
            let (hw_db, boost_db) = hp_curve.split_db(v).unwrap();
            assert_eq!(boost_db, 0.0);
            let split = analog_first_split(hw_db, 31, 1.5);
            assert!(split.line_out_step >= ANALOG_FIRST_LINE_OUT_FLOOR && split.line_out_step <= 31);
            assert!(split.dac_db <= 0.0);
            if hw_db >= -43.5 {
                // Fine digital trim stays within one 1.5 dB Line Out step.
                assert!(split.dac_db > -1.501, "pct={pct} dac_db={}", split.dac_db);
            }
            let combined = analog_first_total_db(split.dac_db, split.line_out_step, 31, 1.5);
            assert!((combined - hw_db).abs() < 1e-4, "pct={pct}: {combined} vs {hw_db}");
            assert!((hp_curve.level(combined) - v).abs() < 1e-4);
        }
        // At 50% (-18 dB), Line Out takes the full 18 dB attenuation (step 19, DAC = 0 dB).
        assert_eq!(analog_first_split(-18.0, 31, 1.5), AnalogFirstSplit { line_out_step: 19, dac_db: 0.0 });
        // At 5% (-45 dB), Line Out bottoms safely at step 2 (-43.5 dB) and DAC takes -1.5 dB.
        assert_eq!(analog_first_split(-45.0, 31, 1.5), AnalogFirstSplit { line_out_step: 2, dac_db: -1.5 });

        // Monotonic ordering: lower first, raise second.
        assert_eq!(analog_first_write_order(25, 22), AnalogFirstWriteOrder::LineOutThenDac);
        assert_eq!(analog_first_write_order(22, 25), AnalogFirstWriteOrder::DacThenLineOut);
        assert_eq!(analog_first_write_order(22, 22), AnalogFirstWriteOrder::DacOnly);
    }

    #[test]
    fn line_out_step_excludes_alsa_tlv_mute_sentinel() {
        // Real Allwinner H700 sun50i-h616-codec Line Out TLV:
        // raw 0..=1 -> SND_CTL_TLV_DB_GAIN_MUTE (-9999999 cB),
        // raw 2..=31 -> -4350..=0 cB at 150 cB (1.5 dB) per step.
        let h700_step = compute_line_out_step_db(0, 31, |raw| match raw {
            0 | 1 => Some(ALSA_TLV_DB_GAIN_MUTE),
            2..=31 => Some(-4350 + (raw - 2) * 150),
            _ => None,
        });
        assert!((h700_step - 1.5).abs() < 1e-5, "expected 1.5 dB/step, got {h700_step}");

        // Higher mute endpoint (raw 0..=3 mute) still resolves non-mute slope.
        let shifted_step = compute_line_out_step_db(0, 31, |raw| match raw {
            0..=3 => Some(ALSA_TLV_DB_GAIN_MUTE),
            4..=31 => Some(-4050 + (raw - 4) * 150),
            _ => None,
        });
        assert!((shifted_step - 1.5).abs() < 1e-5, "got {shifted_step}");

        // Pure linear non-mute control with 2.0 dB/step.
        let linear_step = compute_line_out_step_db(0, 15, |raw| Some(-3000 + raw * 200));
        assert!((linear_step - 2.0).abs() < 1e-5, "got {linear_step}");

        // All-mute or unavailable TLV falls back safely to 1.5 dB.
        assert_eq!(compute_line_out_step_db(0, 31, |_| Some(ALSA_TLV_DB_GAIN_MUTE)), 1.5);
        assert_eq!(compute_line_out_step_db(0, 31, |_| None), 1.5);

        // amixer cget dBrange output with mute sub-range + 1.50 dB active sub-range.
        let amixer_h700 = "\
numid=4,iface=MIXER,name='Line Out Playback Volume'
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=31,step=0
  : values=28
  | dBrange-
    rangemin=0,,rangemax=1
      | dBscale-min=-99999.99dB,step=0.00dB,mute=1
    rangemin=2,,rangemax=31
      | dBscale-min=-43.50dB,step=1.50dB,mute=0
";
        assert!((parse_amixer_line_out_step_db(amixer_h700, 31) - 1.5).abs() < 1e-5);

        // dBminmax containing the -99999.99 dB mute sentinel must fall back to 1.5 dB
        // instead of dividing ~100,000 dB by 31.
        let amixer_mute_minmax = "\
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=31,step=0
  | dBminmax-min=-99999.99dB,max=0.00dB
";
        assert_eq!(parse_amixer_line_out_step_db(amixer_mute_minmax, 31), 1.5);
    }
}
