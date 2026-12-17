//! Shared Linux audio volume control (in-process `libasound.so.2` mixer with
//! `amixer` CLI fallback, USB Audio hotplug switching, and BlueALSA A2DP volume
//! routing).
//!
//! Lives in the raylib/Mesa-free library crate so both `gizlet-launcher` and
//! `gizlet-cli --volume-keys` / `gizlet-system-ui` use `< 0.5 ms` direct ALSA
//! mixer calls without linking `libraylib` or Mesa into resident daemons.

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

use crate::audio_route::{
    ONBOARD_SOFTVOL_CONTROL, ONBOARD_SOFTVOL_CTL_NAME, USB_SOFTVOL_CONTROL, USB_SOFTVOL_CTL_NAME,
};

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
pub const PREFERRED_CONTROLS: [&str; 10] = [
    "Master",
    "Playback",
    "PCM",
    "Headphone",
    "Headset",
    "Speaker",
    "DAC",
    "Digital",
    "Line",
    USB_SOFTVOL_CONTROL,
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
/// span) up to hardware `top` + optional onboard `softvol` `boost`, leaving
/// `0%..=75%` cleanly within hardware attenuation (`0 dB` softvol pass-through).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    pub top: f32,
    pub span: f32,
    pub boost: f32,
}

impl Curve {
    /// Minimal speaker headroom (dB) below 0 dB reserved for direct RK817
    /// Class-D `SPKO` speaker driving (`Playback Mux = SPK` without external amp).
    /// Headphones, external-amp boards via `HP` (`R36MAX2`/`R36S V12`), Allwinner
    /// `DAC`, and USB Audio use `0.0 dB` headroom.
    pub const HEADROOM_DB: f32 = 2.0;
    /// USB Audio DACs/headsets have clean 0 dB full scale and often narrow dB
    /// ranges, so they use no artificial speaker headroom.
    pub const USB_HEADROOM_DB: f32 = 0.0;
    /// Attenuation span below `top` across `0%..=100%` (narrowed from 40 dB so
    /// low steps stay audible while hardware steps stay distinct).
    pub const SPAN_DB: f32 = 36.0;
    /// A narrower usable range is set by percentage instead.
    pub const MIN_SPAN_DB: f32 = 12.0;
    /// Maximum positive digital speaker boost (dB) applied via ALSA `softvol`
    /// above hardware `top` (`0.0` on headphones, USB, and Cast).
    pub const SPEAKER_BOOST_DB: f32 = 8.0;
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

    /// Splits a 0–1 level into `(hw_db, softvol_db)` so hardware mixer handles
    /// all attenuation cleanly (`softvol_db == 0.0` pass-through up to hardware
    /// `top`) and `softvol` only engages positive boost (`0.0..=boost`) near
    /// the top of the speaker curve.
    pub fn split_db(self, value: f32) -> Option<(f32, f32)> {
        let total = self.db(value)?;
        let hw_db = total.min(self.top);
        let sv_db = (total - self.top).clamp(0.0, self.boost);
        Some((hw_db, sv_db))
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
/// and speaker digital boost (`Gizlet Boost`).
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
    /// Hardware headroom below 0 dB:
    /// - `0.0 dB` on Allwinner `DAC` (`H700`/`A133`), headphones, external-amp
    ///   HP-routed boards (`R36MAX2`/`R36S V12` with `'Internal Speakers'`),
    ///   and cards without RK817 `'Playback Mux'`.
    /// - `Curve::HEADROOM_DB` (`2.0 dB`) only when driving direct RK817 `SPK`
    ///   (`has_playback_mux && !has_internal_speakers && !jack_inserted`).
    pub fn headroom_db(self) -> f32 {
        if self.is_dac || self.jack_inserted || self.has_internal_speakers || !self.has_playback_mux {
            0.0
        } else {
            Curve::HEADROOM_DB
        }
    }

    /// Digital boost above `top` via onboard `softvol`:
    /// enabled (`Curve::SPEAKER_BOOST_DB`) for onboard speaker playback and
    /// disabled (`0.0 dB`) whenever headphones are inserted, Cast owns the route,
    /// or `Gizlet Boost` is absent.
    pub fn boost_db(self) -> f32 {
        if !self.has_boost_control || self.jack_inserted || self.cast_active {
            return 0.0;
        }
        Curve::SPEAKER_BOOST_DB
    }

    pub fn curve(self, min: f32, max: f32) -> Option<Curve> {
        Curve::new_with_headroom_and_boost(min, max, self.headroom_db(), self.boost_db())
    }
}

/// Returns whether a control name is Gizlet's onboard `softvol` boost control.
pub fn is_onboard_boost_control(name: &str) -> bool {
    name == ONBOARD_SOFTVOL_CONTROL || name == ONBOARD_SOFTVOL_CTL_NAME
}

/// Parses `amixer -c <card> scontents` for onboard path indicators (`has_internal_speakers`,
/// `has_playback_mux`, `has_boost`) used when falling back to CLI `amixer` control.
pub fn parse_scontents_onboard_flags(scontents: &str) -> (bool, bool, bool) {
    let mut has_internal_speakers = false;
    let mut has_playback_mux = false;
    let mut has_boost = false;
    for line in scontents.lines() {
        if let Some(rest) = line.strip_prefix("Simple mixer control ") {
            let name = rest.split('\'').nth(1).unwrap_or("");
            has_internal_speakers |= name == "Internal Speakers";
            has_playback_mux |= name == "Playback Mux";
            has_boost |= is_onboard_boost_control(name);
        }
    }
    (has_internal_speakers, has_playback_mux, has_boost)
}

/// Returns the speaker headroom to reserve below 0 dB for a chosen mixer
/// control (`0.0` for Allwinner `DAC`).
pub fn effective_headroom_db(control: &str, headroom_db: f32) -> f32 {
    if control == "DAC" { 0.0 } else { headroom_db }
}

/// Returns whether a playback control name represents microphone sidetone /
/// capture / auxiliary monitoring / onboard softvol boost rather than primary
/// hardware playback volume.
pub fn is_ignored_playback_control(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    is_onboard_boost_control(name)
        || lower.contains("mic")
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
    // Universal master controls always win when present (e.g. RK817 Master,
    // USB DAC PCM/Playback).
    for pref in ["Master", "Playback", "PCM"] {
        if let Some(idx) = names.iter().position(|n| n == pref) {
            return Some(idx);
        }
    }
    // On codecs with separate output-stage gains fed by a shared upstream DAC
    // (such as Allwinner A100/A133 exposing DAC + Line Out + Headphone), adjust
    // the shared DAC attenuation so volume keys control both speaker and
    // headphone outputs rather than only Headphone.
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

/// Returns whether a card's playback volume controls include at least one real
/// hardware output volume control (excluding our own `softvol` control and mic
/// sidetone controls).
pub fn has_hardware_playback_control(names: &[String]) -> bool {
    names.iter().any(|n| {
        n != USB_SOFTVOL_CONTROL && n != USB_SOFTVOL_CTL_NAME && !is_ignored_playback_control(n)
    })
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
    crate::process::run_for_with(
        limit,
        program,
        args,
        crate::process::StdinMode::Null,
        crate::process::current_tracker().as_deref(),
    )
}

#[cfg(target_os = "linux")]
struct Amixer {
    card: String,
    control: String,
    db_bounds: Option<(f32, f32)>,
    is_onboard: bool,
    static_headroom_db: f32,
    has_internal_speakers: bool,
    has_playback_mux: bool,
    has_boost: bool,
    jack: JackSwitch,
}

#[cfg(target_os = "linux")]
impl Amixer {
    fn detect_for_card(card: &str, headroom_db: f32, is_onboard: bool) -> Result<Amixer, AudioMissing> {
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
        let mut has_boost = false;
        let names = match run_for(Duration::from_secs(5), "amixer", &["-c", card, "scontents"]) {
            Ok(out) => {
                (has_internal_speakers, has_playback_mux, has_boost) = parse_scontents_onboard_flags(&out);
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
        Ok(Amixer {
            card: card.to_string(),
            control,
            db_bounds,
            is_onboard,
            static_headroom_db: headroom_db,
            has_internal_speakers,
            has_playback_mux,
            has_boost: is_onboard && has_boost,
            jack: JackSwitch::default(),
        })
    }

    fn current_curve(&mut self, jack_override: Option<bool>) -> Option<Curve> {
        let (min, max) = self.db_bounds?;
        if self.is_onboard {
            OnboardPath {
                is_dac: self.control == "DAC",
                has_internal_speakers: self.has_internal_speakers,
                has_playback_mux: self.has_playback_mux,
                jack_inserted: jack_override.unwrap_or_else(|| self.jack.headphones_inserted()),
                cast_active: matches!(crate::audio_route::read_file(), crate::audio_route::Route::Cast),
                has_boost_control: self.has_boost,
            }
            .curve(min, max)
        } else {
            let eff = effective_headroom_db(&self.control, self.static_headroom_db);
            Curve::new_with_headroom(min, max, eff)
        }
    }

    fn set_control(card: &str, control: &str, level: &str, sw: Option<&str>) -> Result<(), String> {
        if let Some(sw) = sw {
            if run_for(Duration::from_secs(5), "amixer", &["-q", "-c", card, "--", "sset", control, level, sw]).is_ok() {
                return Ok(());
            }
        }
        run_for(Duration::from_secs(5), "amixer", &["-q", "-c", card, "--", "sset", control, level]).map(|_| ())
    }

    fn get_with_jack(&mut self, jack_override: Option<bool>) -> Option<f32> {
        let curve = self.current_curve(jack_override);
        let out = run_for(Duration::from_secs(5), "amixer", &["-c", &self.card, "sget", &self.control]).ok()?;
        if amixer_playback_muted(&out) {
            return Some(0.0);
        }
        let pct = bracket(&out, "%]")?;
        match (curve, bracket(&out, "dB]")) {
            (Some(_), Some(_)) if pct == 0.0 => Some(0.0),
            (Some(curve), Some(db)) => {
                let mut total_db = db;
                if curve.boost > 0.0 && self.has_boost {
                    if let Ok(sv_out) = run_for(
                        Duration::from_secs(5),
                        "amixer",
                        &["-c", &self.card, "sget", ONBOARD_SOFTVOL_CONTROL],
                    ) {
                        if let Some(sv_db) = bracket(&sv_out, "dB]") {
                            total_db += sv_db.clamp(0.0, curve.boost);
                        }
                    }
                }
                Some(curve.level(total_db))
            }
            _ => Some(pct / 100.0),
        }
    }

    fn reset_boost(&self) {
        if self.has_boost {
            let _ = Self::set_control(&self.card, ONBOARD_SOFTVOL_CONTROL, "0.00dB", None);
        }
    }
}

#[cfg(target_os = "linux")]
impl VolumeLevel for Amixer {
    fn get(&mut self) -> Option<f32> {
        self.get_with_jack(None)
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        let v = value.clamp(0.0, 1.0);
        let curve = self.current_curve(None);
        if v <= 0.0 {
            self.reset_boost();
            return Self::set_control(&self.card, &self.control, "0%", Some("mute"));
        }
        if let Some(curve) = curve {
            if let Some((hw_db, sv_db)) = curve.split_db(v) {
                if self.has_boost {
                    let _ = Self::set_control(&self.card, ONBOARD_SOFTVOL_CONTROL, &format!("{sv_db:.2}dB"), None);
                }
                return Self::set_control(&self.card, &self.control, &format!("{hw_db:.2}dB"), Some("unmute"));
            }
        }
        self.reset_boost();
        let level = format!("{}%", (v * 100.0).round() as u32);
        Self::set_control(&self.card, &self.control, &level, Some("unmute"))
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
    has_switch: bool,
    is_onboard: bool,
    control_name: String,
    static_headroom_db: f32,
    has_internal_speakers: bool,
    has_playback_mux: bool,
    boost_elem: *mut libc::c_void,
    boost_raw_range: Option<(libc::c_long, libc::c_long)>,
    boost_db_bounds: Option<(f32, f32)>,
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

    fn detect_for_card(card: &str, headroom_db: f32, is_onboard: bool) -> Option<AlsaMixer> {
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
                let mut boost_elem: *mut libc::c_void = std::ptr::null_mut();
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
                                if is_onboard && is_onboard_boost_control(name) {
                                    boost_elem = cur;
                                }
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
                let (boost_raw_range, boost_db_bounds) = if !boost_elem.is_null() {
                    let (mut bmin, mut bmax) = (0 as libc::c_long, 0 as libc::c_long);
                    let raw = (fn_vol_range(boost_elem, &mut bmin, &mut bmax) == 0 && bmax > bmin)
                        .then_some((bmin, bmax));
                    let (mut dmin, mut dmax) = (0 as libc::c_long, 0 as libc::c_long);
                    let dbs = (fn_db_range(boost_elem, &mut dmin, &mut dmax) == 0 && dmax > dmin)
                        .then_some((dmin as f32 / 100.0, dmax as f32 / 100.0));
                    (raw, dbs)
                } else {
                    (None, None)
                };
                let has_switch = fn_has_switch.is_some_and(|f| f(elem) != 0);
                Some(AlsaMixer {
                    lib,
                    mixer,
                    elem,
                    raw_min,
                    raw_max,
                    db_bounds,
                    has_switch,
                    is_onboard,
                    control_name,
                    static_headroom_db: headroom_db,
                    has_internal_speakers,
                    has_playback_mux,
                    boost_elem,
                    boost_raw_range,
                    boost_db_bounds,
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

    fn current_curve(&mut self, jack_override: Option<bool>) -> Option<Curve> {
        let (min, max) = self.db_bounds?;
        if self.is_onboard {
            OnboardPath {
                is_dac: self.control_name == "DAC",
                has_internal_speakers: self.has_internal_speakers,
                has_playback_mux: self.has_playback_mux,
                jack_inserted: jack_override.unwrap_or_else(|| self.jack.headphones_inserted()),
                cast_active: matches!(crate::audio_route::read_file(), crate::audio_route::Route::Cast),
                has_boost_control: !self.boost_elem.is_null(),
            }
            .curve(min, max)
        } else {
            let eff = effective_headroom_db(&self.control_name, self.static_headroom_db);
            Curve::new_with_headroom(min, max, eff)
        }
    }

    fn read_boost_db(&self, max_boost: f32) -> f32 {
        if max_boost <= 0.0 || self.boost_elem.is_null() {
            return 0.0;
        }
        unsafe {
            let mut centi_db: libc::c_long = 0;
            if (self.fn_get_db)(self.boost_elem, 0, &mut centi_db) == 0 {
                (centi_db as f32 / 100.0).clamp(0.0, max_boost)
            } else {
                0.0
            }
        }
    }

    fn set_boost_db(&self, sv_db: f32) {
        if self.boost_elem.is_null() {
            return;
        }
        unsafe {
            let centi_db = (sv_db.max(0.0) * 100.0).round() as libc::c_long;
            if (self.fn_set_db_all)(self.boost_elem, centi_db, 0) == 0 {
                return;
            }
            if let (Some((rmin, rmax)), Some((dmin, dmax))) = (self.boost_raw_range, self.boost_db_bounds) {
                let frac = ((sv_db - dmin) / (dmax - dmin)).clamp(0.0, 1.0);
                let raw = rmin + ((rmax - rmin) as f32 * frac).round() as libc::c_long;
                let _ = (self.fn_set_vol_all)(self.boost_elem, raw.clamp(rmin, rmax));
            }
        }
    }

    fn get_with_jack(&mut self, jack_override: Option<bool>) -> Option<f32> {
        let curve = self.current_curve(jack_override);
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
                    let total_db = centi_db as f32 / 100.0 + self.read_boost_db(curve.boost);
                    return Some(curve.level(total_db));
                }
            }
            Some(((raw - self.raw_min) as f32 / (self.raw_max - self.raw_min) as f32).clamp(0.0, 1.0))
        }
    }
}

#[cfg(target_os = "linux")]
impl VolumeLevel for AlsaMixer {
    fn get(&mut self) -> Option<f32> {
        self.get_with_jack(None)
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        let curve = self.current_curve(None);
        unsafe {
            let v = value.clamp(0.0, 1.0);
            if v <= 0.0 {
                self.set_boost_db(0.0);
                if self.has_switch {
                    if let Some(set_sw) = self.fn_set_switch_all {
                        let _ = set_sw(self.elem, 0);
                    }
                }
                let rc = (self.fn_set_vol_all)(self.elem, self.raw_min);
                return if rc == 0 { Ok(()) } else { Err(format!("alsa volume mute failed ({rc})")) };
            }
            if self.has_switch {
                if let Some(set_sw) = self.fn_set_switch_all {
                    let _ = set_sw(self.elem, 1);
                }
            }
            if let Some(curve) = curve {
                if let Some((hw_db, sv_db)) = curve.split_db(v) {
                    self.set_boost_db(sv_db);
                    let centi_db = (hw_db * 100.0).round() as libc::c_long;
                    let rc = (self.fn_set_db_all)(self.elem, centi_db, 0);
                    if rc == 0 {
                        return Ok(());
                    }
                }
            }
            self.set_boost_db(0.0);
            let raw = self.raw_min + (((self.raw_max - self.raw_min) as f32) * v).round() as libc::c_long;
            let rc = (self.fn_set_vol_all)(self.elem, raw.clamp(self.raw_min, self.raw_max));
            if rc == 0 { Ok(()) } else { Err(format!("alsa volume set failed ({rc})")) }
        }
    }
}

/// Checks whether ALSA card `card` exposes at least one real hardware playback
/// volume control (excluding `Gizlet USB` softvol and mic sidetone controls).
pub fn card_has_hardware_playback_volume(card: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if let Some(names) = list_card_playback_volume_controls(card) {
            return has_hardware_playback_control(&names);
        }
        let card_s = card.to_string();
        if let Ok(out) = run_for(Duration::from_secs(3), "amixer", &["-c", &card_s, "scontents"]) {
            let names = parse_amixer_playback_volume_controls(&out);
            return has_hardware_playback_control(&names);
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = card;
        true
    }
}

#[cfg(target_os = "linux")]
fn list_card_playback_volume_controls(card: u32) -> Option<Vec<String>> {
    if !Path::new(&format!("/proc/asound/card{card}")).exists() {
        return None;
    }
    unsafe {
        let lib_name = CString::new("libasound.so.2").ok()?;
        let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return None;
        }
        let res = (|| -> Option<Vec<String>> {
            type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, libc::c_int) -> libc::c_int;
            type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
            type AttachFn = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_char) -> libc::c_int;
            type RegFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, *mut *mut libc::c_void) -> libc::c_int;
            type LoadFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
            type FirstFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
            type NextFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
            type NameFn = unsafe extern "C" fn(*mut libc::c_void) -> *const libc::c_char;
            type HasFlagFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;

            let fn_open: OpenFn = AlsaMixer::sym(lib, "snd_mixer_open")?;
            let fn_close: CloseFn = AlsaMixer::sym(lib, "snd_mixer_close")?;
            let fn_attach: AttachFn = AlsaMixer::sym(lib, "snd_mixer_attach")?;
            let fn_reg: RegFn = AlsaMixer::sym(lib, "snd_mixer_selem_register")?;
            let fn_load: LoadFn = AlsaMixer::sym(lib, "snd_mixer_load")?;
            let fn_first: FirstFn = AlsaMixer::sym(lib, "snd_mixer_first_elem")?;
            let fn_next: NextFn = AlsaMixer::sym(lib, "snd_mixer_elem_next")?;
            let fn_name: NameFn = AlsaMixer::sym(lib, "snd_mixer_selem_get_name")?;
            let fn_has_vol: HasFlagFn = AlsaMixer::sym(lib, "snd_mixer_selem_has_playback_volume")?;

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
            let mut names = Vec::new();
            let mut cur = fn_first(mixer);
            while !cur.is_null() {
                if fn_has_vol(cur) != 0 {
                    let ptr = fn_name(cur);
                    if !ptr.is_null() {
                        if let Ok(name) = CStr::from_ptr(ptr).to_str() {
                            names.push(name.to_string());
                        }
                    }
                }
                cur = fn_next(cur);
            }
            fn_close(mixer);
            Some(names)
        })();
        libc::dlclose(lib);
        res
    }
}

/// Resolves the initial hardware-mixer level when a USB Audio device is newly
/// attached: applies any persisted per-`usbid` setting (including mute -> 0.0),
/// otherwise raises a silent 0% hardware default to a comfortable 50%.
pub fn initial_usb_hardware_level(
    current: Option<f32>,
    saved: Option<crate::device_levels::SavedVolume>,
) -> Option<f32> {
    if let Some(saved) = saved {
        return Some(saved.effective_level());
    }
    current.is_some_and(|v| v <= 0.01).then_some(0.5)
}

/// Resolves the initial `softvol` level when a pure-digital USB Audio DAC is
/// newly attached: applies any persisted per-`usbid` setting, otherwise sets
/// freshly created `Gizlet USB` controls to 70%.
pub fn initial_usb_softvol_level(
    existed: bool,
    saved: Option<crate::device_levels::SavedVolume>,
) -> Option<f32> {
    if let Some(saved) = saved {
        return Some(saved.effective_level());
    }
    (!existed).then_some(0.7)
}

/// Directly sets the onboard ALSA hardware mixer volume (ignoring active USB or
/// Bluetooth routes), used for once-per-boot restoration. Ensures the onboard
/// `softvol` route and `Gizlet Boost` control are initialized first when sound
/// goes onboard so both `gizlet-system-ui` and Launcher's OTA fallback restore
/// the saved level against the exact same curve before stamping.
pub fn set_onboard_volume(value: f32) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        ensure_onboard_softvol_if_onboard();
        let (_, mut mixer) = HardwareMixer::detect_onboard()
            .map_err(|missing| format!("onboard audio mixer unavailable: {missing:?}"))?;
        mixer.set(value.clamp(0.0, 1.0))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = value;
        Err("onboard audio mixer unavailable".into())
    }
}

#[cfg(target_os = "linux")]
fn ensure_onboard_softvol_if_onboard() {
    let Some(card) = crate::usb_audio::onboard_card_from(Path::new("/proc/asound")) else {
        return;
    };
    let has_boost = list_card_playback_volume_controls(card)
        .is_some_and(|names| names.iter().any(|n| n == ONBOARD_SOFTVOL_CONTROL));
    if has_boost
        || crate::usb_audio::active_playback_card().is_some()
        || crate::bluetooth::active_routed_pcm().is_some()
    {
        return;
    }
    let conf_path = Path::new(crate::bluetooth::ASOUND_CONF);
    let existing = fs::read_to_string(conf_path).ok();
    if matches!(
        crate::audio_route::read(existing.as_deref()),
        crate::audio_route::Route::Onboard
    ) {
        let mic = crate::bluetooth::active_atvv_mic_route();
        let desired = crate::audio_route::onboard_with_mic(card, mic.as_ref());
        if existing.as_deref() != Some(desired.as_str()) {
            let _ = crate::write_readable(conf_path, desired.as_bytes());
        }
        let _ = materialize_onboard_softvol(card);
    }
}

/// Ensures a newly attached USB Audio card is unmuted and initialized to its
/// persisted per-`usbid` volume (if any), or raised from 0% to 50% on first
/// use so plugging in a headset immediately produces sound without blasting
/// full scale. Intended to be called once on attach / route transition.
pub fn prepare_usb_card_mixer(card: u32, saved: Option<crate::device_levels::SavedVolume>) {
    #[cfg(target_os = "linux")]
    {
        unsafe {
            let Ok(lib_name) = CString::new("libasound.so.2") else { return };
            let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if !lib.is_null() {
                let _ = (|| -> Option<()> {
                    type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, libc::c_int) -> libc::c_int;
                    type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                    type AttachFn = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_char) -> libc::c_int;
                    type RegFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, *mut *mut libc::c_void) -> libc::c_int;
                    type LoadFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                    type FirstFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
                    type NextFn = unsafe extern "C" fn(*mut libc::c_void) -> *mut libc::c_void;
                    type NameFn = unsafe extern "C" fn(*mut libc::c_void) -> *const libc::c_char;
                    type HasFlagFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
                    type SetSwFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int;

                    let fn_open: OpenFn = AlsaMixer::sym(lib, "snd_mixer_open")?;
                    let fn_close: CloseFn = AlsaMixer::sym(lib, "snd_mixer_close")?;
                    let fn_attach: AttachFn = AlsaMixer::sym(lib, "snd_mixer_attach")?;
                    let fn_reg: RegFn = AlsaMixer::sym(lib, "snd_mixer_selem_register")?;
                    let fn_load: LoadFn = AlsaMixer::sym(lib, "snd_mixer_load")?;
                    let fn_first: FirstFn = AlsaMixer::sym(lib, "snd_mixer_first_elem")?;
                    let fn_next: NextFn = AlsaMixer::sym(lib, "snd_mixer_elem_next")?;
                    let fn_name: NameFn = AlsaMixer::sym(lib, "snd_mixer_selem_get_name")?;
                    let fn_has_sw: HasFlagFn = AlsaMixer::sym(lib, "snd_mixer_selem_has_playback_switch")?;
                    let fn_set_sw: SetSwFn = AlsaMixer::sym(lib, "snd_mixer_selem_set_playback_switch_all")?;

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
                    let mut cur = fn_first(mixer);
                    while !cur.is_null() {
                        if fn_has_sw(cur) != 0 {
                            let ptr = fn_name(cur);
                            let name = if ptr.is_null() {
                                ""
                            } else {
                                CStr::from_ptr(ptr).to_str().unwrap_or("")
                            };
                            if !is_ignored_playback_control(name) {
                                let _ = fn_set_sw(cur, 1);
                            }
                        }
                        cur = fn_next(cur);
                    }
                    fn_close(mixer);
                    Some(())
                })();
                libc::dlclose(lib);
            }
        }
        // Apply persisted per-usbid volume when present; otherwise raise a 0% default to 50%.
        let card_s = card.to_string();
        if let Ok(mut mixer) = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB, false) {
            if let Some(target) = initial_usb_hardware_level(mixer.get(), saved) {
                let _ = mixer.set(target);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (card, saved);
    }
}

#[cfg(target_os = "linux")]
fn open_close_default_pcm() {
    unsafe {
        let Ok(lib_name) = CString::new("libasound.so.2") else { return };
        let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return;
        }
        type FreeCfgFn = unsafe extern "C" fn() -> libc::c_int;
        type OpenFn = unsafe extern "C" fn(
            *mut *mut libc::c_void,
            *const libc::c_char,
            libc::c_int,
            libc::c_int,
        ) -> libc::c_int;
        type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;

        if let Some(free_cfg) = AlsaMixer::sym::<FreeCfgFn>(lib, "snd_config_update_free_global") {
            let _ = free_cfg();
        }
        if let (Some(pcm_open), Some(pcm_close)) = (
            AlsaMixer::sym::<OpenFn>(lib, "snd_pcm_open"),
            AlsaMixer::sym::<CloseFn>(lib, "snd_pcm_close"),
        ) {
            if let Ok(dev) = CString::new("default") {
                let mut pcm: *mut libc::c_void = std::ptr::null_mut();
                // SND_PCM_STREAM_PLAYBACK = 0, SND_PCM_NONBLOCK = 1
                if pcm_open(&mut pcm, dev.as_ptr(), 0, 1) >= 0 && !pcm.is_null() {
                    let _ = pcm_close(pcm);
                }
            }
        }
        libc::dlclose(lib);
    }
}

/// Opens and closes ALSA's `"default"` playback PCM once so a freshly configured
/// `softvol` control (`Gizlet USB`) is materialized in kernel ALSA immediately
/// before the first app opens audio. Applies any persisted per-`usbid` volume,
/// or initializes newly created controls to 70%.
pub fn materialize_softvol_default(card: u32, saved: Option<crate::device_levels::SavedVolume>) {
    #[cfg(target_os = "linux")]
    {
        let existed = list_card_playback_volume_controls(card)
            .is_some_and(|names| names.iter().any(|n| n == USB_SOFTVOL_CONTROL));
        open_close_default_pcm();
        if let Some(target) = initial_usb_softvol_level(existed, saved) {
            let card_s = card.to_string();
            if let Ok(mut mixer) = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB, false) {
                let _ = mixer.set(target);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (card, saved);
    }
}

/// Opens and closes ALSA's `"default"` playback PCM once when the dynamics
/// boost control (`Gizlet Boost`) has not yet been registered in kernel ALSA,
/// ensuring root creates the control at `0.0 dB` unity pass-through before apps
/// launch.
pub fn materialize_onboard_softvol(card: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        if !crate::audio_route::has_gizlet_boost_plugin() {
            return false;
        }
        if crate::usb_audio::onboard_card_from(Path::new("/proc/asound")).is_none() {
            return false;
        }
        let Some(names) = list_card_playback_volume_controls(card) else {
            return false;
        };
        if names.iter().any(|n| n == ONBOARD_SOFTVOL_CONTROL) {
            return false;
        }
        open_close_default_pcm();
        list_card_playback_volume_controls(card)
            .is_some_and(|names| names.iter().any(|n| n == ONBOARD_SOFTVOL_CONTROL))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = card;
        false
    }
}

#[cfg(target_os = "linux")]
enum HardwareMixer {
    Direct(AlsaMixer),
    Cli(Amixer),
}

#[cfg(target_os = "linux")]
impl HardwareMixer {
    fn detect_for_card(card: &str, headroom_db: f32, is_onboard: bool) -> Result<HardwareMixer, AudioMissing> {
        let cards = fs::read_to_string(Path::new("/proc/asound/cards")).unwrap_or_default();
        let cards = cards.trim();
        if cards.is_empty() || cards.contains("no soundcards") {
            return Err(AudioMissing::NoHardware);
        }
        if let Some(direct) = AlsaMixer::detect_for_card(card, headroom_db, is_onboard) {
            return Ok(HardwareMixer::Direct(direct));
        }
        Amixer::detect_for_card(card, headroom_db, is_onboard).map(HardwareMixer::Cli)
    }

    fn detect_onboard() -> Result<(u32, HardwareMixer), AudioMissing> {
        let card = crate::usb_audio::onboard_card();
        let card_s = card.to_string();
        Self::detect_for_card(&card_s, Curve::HEADROOM_DB, true).map(|m| (card, m))
    }

    fn needs_boost_reopen(&self) -> bool {
        match self {
            HardwareMixer::Direct(m) => m.is_onboard && m.boost_elem.is_null(),
            HardwareMixer::Cli(m) => m.is_onboard && !m.has_boost,
        }
    }

    fn get_with_jack(&mut self, jack_override: Option<bool>) -> Option<f32> {
        match self {
            HardwareMixer::Direct(m) => m.get_with_jack(jack_override),
            HardwareMixer::Cli(m) => m.get_with_jack(jack_override),
        }
    }

    fn reset_boost(&mut self) {
        match self {
            HardwareMixer::Direct(m) => m.set_boost_db(0.0),
            HardwareMixer::Cli(m) => m.reset_boost(),
        }
    }
}

#[cfg(target_os = "linux")]
impl VolumeLevel for HardwareMixer {
    fn get(&mut self) -> Option<f32> {
        self.get_with_jack(None)
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        match self {
            HardwareMixer::Direct(m) => m.set(value),
            HardwareMixer::Cli(m) => m.set(value),
        }
    }
}

/// Output volume that follows the active audio target: BlueALSA A2DP volume
/// while `/run/gizlet-asound.conf` routes sound to a connected Bluetooth
/// speaker, USB Audio mixer volume while routed to an attached USB Audio
/// device, otherwise the onboard ALSA hardware mixer.
#[cfg(target_os = "linux")]
pub struct AudioVolume {
    onboard: Option<(u32, HardwareMixer)>,
    usb: Option<(u32, String, HardwareMixer)>,
}

#[cfg(target_os = "linux")]
impl AudioVolume {
    pub fn detect() -> Result<AudioVolume, AudioMissing> {
        let onboard = HardwareMixer::detect_onboard();
        let usb_route = match crate::audio_route::read_file() {
            crate::audio_route::Route::Usb(u) => Some(u),
            _ => None,
        };
        let usb = usb_route.as_ref().and_then(|u| {
            let card_s = u.card.to_string();
            HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB, false)
                .ok()
                .map(|m| (u.card, u.usbid.clone(), m))
        });
        match onboard {
            Ok(hw) => Ok(AudioVolume { onboard: Some(hw), usb }),
            Err(missing) => {
                if usb.is_some()
                    || usb_route.is_some()
                    || crate::bluetooth::active_routed_pcm().is_some()
                {
                    Ok(AudioVolume { onboard: None, usb })
                } else {
                    Err(missing)
                }
            }
        }
    }

    /// Reconciles cached mixer handles against the current route so unplugging
    /// a USB Audio device releases `/dev/snd/controlC*` immediately instead of
    /// keeping the ALSA card index pinned.
    pub fn sync_target(&mut self) {
        if let crate::audio_route::Route::Usb(u) = crate::audio_route::read_file() {
            let matches = self
                .usb
                .as_ref()
                .is_some_and(|(card, id, _)| *card == u.card && *id == u.usbid);
            if !matches {
                self.usb = None;
                let card_s = u.card.to_string();
                if let Ok(m) = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB, false) {
                    self.usb = Some((u.card, u.usbid, m));
                }
            }
        } else {
            self.usb = None;
            if self.onboard.as_ref().is_some_and(|(_, m)| m.needs_boost_reopen()) {
                self.onboard = None;
            }
        }
    }

    /// Reopens the cached onboard mixer handle so newly materialized ALSA
    /// elements (`Gizlet Boost`) are attached cleanly.
    pub fn refresh_onboard(&mut self) {
        self.onboard = None;
    }

    /// Reads the live onboard mixer level interpreted under the given `headphones`
    /// jack state (`false` = speaker curve with boost/SPK headroom, `true` =
    /// headphone curve), independent of the active USB/Bluetooth route.
    pub fn read_onboard_for_jack(&mut self, headphones: bool) -> Option<f32> {
        self.onboard_mixer_mut()?.get_with_jack(Some(headphones))
    }

    /// Sets the onboard hardware + `Gizlet Boost` mixer directly according to
    /// the current onboard jack state, independent of active external routes.
    pub fn set_onboard(&mut self, value: f32) -> Result<(), String> {
        match self.onboard_mixer_mut() {
            Some(hw) => hw.set(value),
            None => Err("no onboard audio mixer".into()),
        }
    }

    /// Clears `Gizlet Boost` back to `0.0 dB` unity pass-through immediately
    /// without waiting for onboard playback to resume.
    pub fn reset_onboard_boost(&mut self) {
        if let Some(hw) = self.onboard_mixer_mut() {
            hw.reset_boost();
        }
    }

    fn usb_mixer_mut(&mut self, card: u32, usbid: &str, force_reopen: bool) -> Option<&mut HardwareMixer> {
        let matches = !force_reopen
            && self
                .usb
                .as_ref()
                .is_some_and(|(c, id, _)| *c == card && id == usbid);
        if !matches {
            self.usb = None;
            let card_s = card.to_string();
            let m = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB, false).ok()?;
            self.usb = Some((card, usbid.to_string(), m));
        }
        self.usb.as_mut().map(|(_, _, m)| m)
    }

    fn onboard_mixer_mut(&mut self) -> Option<&mut HardwareMixer> {
        let card = crate::usb_audio::onboard_card();
        // Refresh cached handles when `Gizlet Boost` appears in `/run/gizlet-asound.conf`
        // (e.g. Launcher booted while USB/BT owned audio and then returned onboard) so
        // Settings sliders see the exact same boosted curve as `gizlet-system-ui`.
        let needs_refresh = match self.onboard.as_ref() {
            Some((c, m)) if *c == card => {
                m.needs_boost_reopen()
                    && fs::read_to_string(crate::bluetooth::ASOUND_CONF)
                        .is_ok_and(|t| t.contains(ONBOARD_SOFTVOL_CTL_NAME))
            }
            _ => true,
        };
        if needs_refresh {
            self.onboard = HardwareMixer::detect_for_card(&card.to_string(), Curve::HEADROOM_DB, true)
                .ok()
                .map(|m| (card, m));
        }
        self.onboard.as_mut().map(|(_, m)| m)
    }
}

#[cfg(target_os = "linux")]
impl VolumeLevel for AudioVolume {
    fn get(&mut self) -> Option<f32> {
        if let Some(pcm) = crate::bluetooth::active_routed_pcm() {
            self.usb = None;
            if let Ok(out) = run_for(Duration::from_secs(3), crate::bluetooth::BLUEALSA_CLI, &["volume", &pcm.path]) {
                if let Some(level) = crate::bluetooth::parse_bluealsa_volume(&out) {
                    return Some(level);
                }
            }
        }
        if let crate::audio_route::Route::Usb(usb) = crate::audio_route::read_file() {
            if let Some(level) = self.usb_mixer_mut(usb.card, &usb.usbid, false).and_then(|m| m.get()) {
                return Some(level);
            }
            // Retry once in case a softvol control was just materialized or card re-enumerated.
            return self.usb_mixer_mut(usb.card, &usb.usbid, true).and_then(|m| m.get());
        }
        self.usb = None;
        self.onboard_mixer_mut()?.get()
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        if let Some(pcm) = crate::bluetooth::active_routed_pcm() {
            self.usb = None;
            let cli = crate::bluetooth::BLUEALSA_CLI;
            if value <= 0.0 {
                let _ = run_for(Duration::from_secs(3), cli, &["volume", &pcm.path, "0"]);
                return run_for(Duration::from_secs(3), cli, &["mute", &pcm.path, "on"]).map(|_| ());
            }
            let _ = run_for(Duration::from_secs(3), cli, &["mute", &pcm.path, "off"]);
            let level = crate::bluetooth::format_bluealsa_volume(value).to_string();
            return run_for(Duration::from_secs(3), cli, &["volume", &pcm.path, &level]).map(|_| ());
        }
        if let crate::audio_route::Route::Usb(usb) = crate::audio_route::read_file() {
            if let Some(m) = self.usb_mixer_mut(usb.card, &usb.usbid, false) {
                if m.set(value).is_ok() {
                    return Ok(());
                }
            }
            return match self.usb_mixer_mut(usb.card, &usb.usbid, true) {
                Some(m) => m.set(value),
                None => Err("USB audio mixer unavailable".into()),
            };
        }
        self.usb = None;
        match self.onboard_mixer_mut() {
            Some(hw) => hw.set(value),
            None => Err("no audio device".into()),
        }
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

        // Direct RK817 Class-D SPK curve reserves minimal 2 dB headroom over 36 dB span.
        let curve = Curve::new(-95.0, 0.0).unwrap();
        assert_eq!(curve, Curve { top: -2.0, span: 36.0, boost: 0.0 });
        assert_eq!(curve.db(0.0), None);
        assert!((curve.db(1.0).unwrap() - (-2.0)).abs() < 1e-4);
        // Perceptual knee at 50%: upper half covers 37.5% (3/8) of span (-15.50 dB).
        assert!((curve.db(0.5).unwrap() - (-15.5)).abs() < 1e-4);
        assert!((curve.level(-2.0) - 1.0).abs() < 1e-4);
        assert!((curve.level(0.0) - 1.0).abs() < 1e-4);
        assert!((curve.level(-15.5) - 0.5).abs() < 1e-4);
        assert_eq!(curve.level(-38.0), 0.0);
        assert_eq!(curve.level(-95.0), 0.0);

        // USB Audio DAC uses 0 dB headroom so full scale is not attenuated.
        let usb_curve = Curve::new_with_headroom(-45.0, 0.0, Curve::USB_HEADROOM_DB).unwrap();
        assert_eq!(usb_curve, Curve { top: 0.0, span: 36.0, boost: 0.0 });
        assert!((usb_curve.db(1.0).unwrap() - 0.0).abs() < 1e-4);
        assert!((usb_curve.db(0.5).unwrap() - (-13.5)).abs() < 1e-4);

        assert_eq!(Curve::new(-12.0, 0.0), None);
        assert_eq!(
            Curve::new_with_headroom(-20.0, 0.0, Curve::USB_HEADROOM_DB),
            Some(Curve { top: 0.0, span: 20.0, boost: 0.0 })
        );
        assert_eq!(
            Curve::new(-22.0, 0.0),
            Some(Curve { top: -2.0, span: 20.0, boost: 0.0 })
        );

        // Allwinner sun4i-codec DAC uses 0 dB headroom while RK817 Master SPK keeps 2 dB.
        assert_eq!(effective_headroom_db("Master", Curve::HEADROOM_DB), Curve::HEADROOM_DB);
        assert_eq!(effective_headroom_db("DAC", Curve::HEADROOM_DB), 0.0);
        let dac_curve = Curve::new_with_headroom(-73.08, 0.0, effective_headroom_db("DAC", Curve::HEADROOM_DB)).unwrap();
        assert_eq!(dac_curve, Curve { top: 0.0, span: 36.0, boost: 0.0 });
        assert!((dac_curve.db(1.0).unwrap() - 0.0).abs() < 1e-4);
    }

    #[test]
    fn onboard_path_chooses_headroom_boost_and_gain_staging_per_board() {
        // R36MAX2 / R36S V12 (Playback Mux + Internal Speakers amp):
        // full 0 dB hardware scale + +8 dB softvol on speaker, 0 dB boost on headphones.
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
        let c_max2 = max2_spk.curve(-95.0, 0.0).unwrap();
        assert_eq!(c_max2, Curve { top: 0.0, span: 36.0, boost: 8.0 });
        assert_eq!(c_max2.split_db(1.0), Some((0.0, 8.0)));
        // Below 75% softvol stays at exact 0.0 dB unity pass-through.
        let (hw75, sv75) = c_max2.split_db(0.75).unwrap();
        assert!(hw75 < 0.0 && sv75 == 0.0, "expected unity softvol at 75%, got ({hw75}, {sv75})");

        let max2_hp = OnboardPath { jack_inserted: true, ..max2_spk };
        assert_eq!(max2_hp.headroom_db(), 0.0);
        assert_eq!(max2_hp.boost_db(), 0.0);

        // R36S V30 / V20 / G80CA / K36 (Playback Mux without Internal Speakers):
        // 2 dB hardware SPK margin + +8 dB softvol (+6 dB net); 0 dB / 0 dB on HP.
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
        let c_v30 = v30_spk.curve(-95.0, 0.0).unwrap();
        assert_eq!(c_v30.split_db(1.0), Some((-2.0, 8.0)));
        let v30_hp = OnboardPath { jack_inserted: true, ..v30_spk };
        assert_eq!(v30_hp.headroom_db(), 0.0);
        assert_eq!(v30_hp.boost_db(), 0.0);

        // H700 / A133 (DAC, no Playback Mux): 0 dB headroom; boost on speaker only.
        let h700_spk = OnboardPath {
            is_dac: true,
            has_internal_speakers: false,
            has_playback_mux: false,
            jack_inserted: false,
            cast_active: false,
            has_boost_control: true,
        };
        assert_eq!(h700_spk.headroom_db(), 0.0);
        assert_eq!(h700_spk.boost_db(), Curve::SPEAKER_BOOST_DB);
        // Verify all 20 steps round-trip cleanly even with 1.16 dB Allwinner DAC steps.
        let c_h700 = h700_spk.curve(-73.08, 0.0).unwrap();
        let dac_step = 73.08_f32 / 63.0;
        for s in 1..=20u8 {
            let v = f32::from(s) / 20.0;
            let (hw_req, sv_req) = c_h700.split_db(v).unwrap();
            let hw_idx = ((hw_req - (-73.08)) / dac_step).round().clamp(0.0, 63.0);
            let hw_act = -73.08 + hw_idx * dac_step;
            let sv_act = (sv_req * 5.0).round() / 5.0; // 0.2 dB softvol step
            let back = (c_h700.level(hw_act + sv_act) * 20.0).round() as u8;
            assert_eq!(back, s, "H700 DAC roundtrip mismatch at step {s}");
        }

        // Cast disables speaker boost even while jack is unplugged.
        let cast = OnboardPath { cast_active: true, ..h700_spk };
        assert_eq!(cast.boost_db(), 0.0);

        // Parses scontents onboard flags for Max2 vs V30 vs H700.
        let max2_sc = "\
Simple mixer control 'Master',0
  Capabilities: pvolume pvolume-joined
Simple mixer control 'Playback Mux',0
  Capabilities: enum
  Items: 'SPK' 'HP'
  Item0: 'HP'
Simple mixer control 'Internal Speakers',0
  Capabilities: pswitch
Simple mixer control 'Gizlet Boost',0
  Capabilities: pvolume
";
        assert_eq!(parse_scontents_onboard_flags(max2_sc), (true, true, true));
        assert_eq!(
            parse_scontents_onboard_flags("Simple mixer control 'DAC',0\n  Capabilities: pvolume\n"),
            (false, false, false)
        );
        assert!(is_onboard_boost_control(ONBOARD_SOFTVOL_CONTROL));
        assert!(is_ignored_playback_control(ONBOARD_SOFTVOL_CONTROL));
        assert!(!has_hardware_playback_control(&["Mic".into(), ONBOARD_SOFTVOL_CONTROL.into()]));
    }

    #[test]
    fn selects_usb_playback_controls_and_skips_mic_sidetone() {
        // USB headset exposing Mic playback sidetone before Headset output.
        let headset = vec!["Mic".into(), "Headset".into()];
        assert_eq!(select_playback_control(&headset), Some(1));
        assert!(has_hardware_playback_control(&headset));

        // Vendor-named USB DAC control with Mic sidetone first.
        let vendor = vec!["Mic".into(), "USB Audio Earphone".into()];
        assert_eq!(select_playback_control(&vendor), Some(1));
        assert!(has_hardware_playback_control(&vendor));

        // Pure-digital DAC with only softvol control + Mic sidetone reports NO hardware playback volume.
        let softvol_only = vec!["Mic".into(), USB_SOFTVOL_CONTROL.into()];
        assert!(!has_hardware_playback_control(&softvol_only));
        assert_eq!(select_playback_control(&softvol_only), Some(1));

        // Parsing `amixer scontents` skips capture-only Mic and keeps playback controls.
        let scontents = "\
Simple mixer control 'PCM',0
  Capabilities: pvolume pswitch
  Playback channels: Front Left - Front Right
  Limits: Playback 0 - 151
Simple mixer control 'Mic',0
  Capabilities: cvolume cvolume-joined cswitch cswitch-joined
  Capture channels: Mono
  Limits: Capture 0 - 35
";
        assert_eq!(parse_amixer_playback_volume_controls(scontents), vec!["PCM"]);
    }

    #[test]
    fn usb_initial_levels_prefer_saved_volume_and_preserve_first_use_defaults() {
        use crate::device_levels::SavedVolume;

        // Hardware USB mixer: saved level overrides any hardware default (including muted -> 0.0).
        assert_eq!(
            initial_usb_hardware_level(Some(1.0), Some(SavedVolume::new(40, false))),
            Some(0.4)
        );
        assert_eq!(
            initial_usb_hardware_level(Some(0.8), Some(SavedVolume::new(40, true))),
            Some(0.0)
        );
        // Without a saved entry, only a silent 0% hardware default is raised to 50%.
        assert_eq!(initial_usb_hardware_level(Some(0.0), None), Some(0.5));
        assert_eq!(initial_usb_hardware_level(Some(0.6), None), None);

        // Softvol USB DAC: saved level always applies on attach; otherwise 70% only when newly created.
        assert_eq!(
            initial_usb_softvol_level(false, Some(SavedVolume::new(35, false))),
            Some(0.35)
        );
        assert_eq!(
            initial_usb_softvol_level(true, Some(SavedVolume::new(35, true))),
            Some(0.0)
        );
        assert_eq!(initial_usb_softvol_level(false, None), Some(0.7));
        assert_eq!(initial_usb_softvol_level(true, None), None);
    }

    #[test]
    fn selects_shared_dac_control_on_a133_codec() {
        // Exact playback controls exposed by sun50i-a100-codec (Brick Pro):
        // DAC is the shared upstream attenuation feeding both LINEOUT (speaker)
        // and HPOUT (headphone), so it must beat Headphone and Line Out.
        let a133_scontents = "\
Simple mixer control 'Headphone',0
  Capabilities: pvolume pvolume-joined pswitch pswitch-joined
  Playback channels: Mono
  Limits: Playback 0 - 7
Simple mixer control 'Line Out',0
  Capabilities: pvolume pvolume-joined pswitch
  Playback channels: Front Left - Front Right
  Limits: Playback 0 - 31
Simple mixer control 'Speaker',0
  Capabilities: pswitch pswitch-joined
  Playback channels: Mono
Simple mixer control 'DAC',0
  Capabilities: pvolume pvolume-joined
  Playback channels: Mono
  Limits: Playback 0 - 63
";
        let controls = parse_amixer_playback_volume_controls(a133_scontents);
        assert_eq!(controls, vec!["Headphone", "Line Out", "DAC"]);
        let selected = select_playback_control(&controls).expect("select A133 volume control");
        assert_eq!(controls[selected], "DAC");

        // H700 (sun50i-h616-codec: DAC + Line Out) also selects DAC.
        let h700 = vec!["Line Out".into(), "DAC".into()];
        assert_eq!(select_playback_control(&h700), Some(1));

        // RK817 (Master + Headphone + Line Out + DAC) still prefers Master.
        let rk817 = vec!["Headphone".into(), "Line Out".into(), "DAC".into(), "Master".into()];
        assert_eq!(select_playback_control(&rk817), Some(3));

        // Single-output USB Headphone + DAC still prefers Headphone when no Line Out/Speaker exists.
        let usb_hp = vec!["DAC".into(), "Headphone".into()];
        assert_eq!(select_playback_control(&usb_hp), Some(1));
    }
}
