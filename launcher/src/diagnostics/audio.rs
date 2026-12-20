//! Privileged audio hardware diagnostic backend for R36 / RK817 handhelds.
//!
//! Provides ALSA card & mixer control (`amixer`), non-blocking `SW_HEADPHONE_INSERT`
//! evdev jack monitoring, `/sys/kernel/debug/gpio` & Linux GPIO cdev v2 ioctl line
//! override (`GPIO3_PA7`), `clk_i2s1_out` and PCM status inspection, RK817 codec
//! regmap (`0x12..=0x4f`) decoding, `pmdown_time` tuning, `gizlet-audio-jack`
//! pause/resume, in-memory 16-bit stereo WAV synthesis, and automatic full
//! state restoration on exit/`Drop`.

use std::collections::{BTreeMap, HashSet};
use std::f32::consts::TAU;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use super::{
    detect_board_model_from, find_gpio_by_label, find_gpio_pin, format_utc_timestamp,
    parse_debug_gpio, read_optional_trimmed, write_sysfs, BoardModel, DebugGpioPin,
    DEBUG_GPIO_PATH, DT_COMPATIBLE_PATH, DT_MODEL_PATH,
};

/// Rockchip `GPIO2_PC6` (`(2, 22)`): 3.5mm headphone jack detect pin.
pub const HP_DET_GPIO: (u32, u32) = (2, 22);
/// Rockchip `GPIO3_PA7` (`(3, 7)`): external speaker amplifier enable pin.
pub const EXT_AMP_GPIO: (u32, u32) = (3, 7);
/// Systemd unit paused during manual jack/speaker isolation diagnostics.
pub const AUDIO_JACK_SERVICE: &str = "gizlet-audio-jack.service";
/// Default snapshot log file path.
pub const DEFAULT_SNAPSHOT_LOG: &str = "/var/lib/gizlet/device/diagnostics/audio-snapshots.log";

#[cfg(target_os = "linux")]
const EV_SW: u16 = 0x05;
const SW_HEADPHONE_INSERT: u16 = 0x02;

/// Paths used by audio diagnostics; override fields for deterministic unit tests.
#[derive(Debug, Clone)]
pub struct AudioPaths {
    pub asound_dir: PathBuf,
    pub sound_class_dir: PathBuf,
    pub platform_devices_dir: PathBuf,
    pub debug_gpio: PathBuf,
    pub clk_summary: PathBuf,
    pub regmap_dir: PathBuf,
    pub pmdown_time: PathBuf,
    pub compatible: PathBuf,
    pub model: PathBuf,
    pub sys_input: PathBuf,
    pub proc_bus_input: PathBuf,
    pub snapshot_log: PathBuf,
    pub wav_temp_dir: PathBuf,
}

impl Default for AudioPaths {
    fn default() -> Self {
        Self {
            asound_dir: PathBuf::from("/proc/asound"),
            sound_class_dir: PathBuf::from("/sys/class/sound"),
            platform_devices_dir: PathBuf::from("/sys/devices/platform"),
            debug_gpio: PathBuf::from(DEBUG_GPIO_PATH),
            clk_summary: PathBuf::from("/sys/kernel/debug/clk/clk_summary"),
            regmap_dir: PathBuf::from("/sys/kernel/debug/regmap"),
            pmdown_time: PathBuf::from("/sys/module/snd_soc_core/parameters/pmdown_time"),
            compatible: PathBuf::from(DT_COMPATIBLE_PATH),
            model: PathBuf::from(DT_MODEL_PATH),
            sys_input: PathBuf::from("/sys/class/input"),
            proc_bus_input: PathBuf::from("/proc/bus/input/devices"),
            snapshot_log: crate::profiles::system_device_path("diagnostics/audio-snapshots.log"),
            wav_temp_dir: PathBuf::from("/run/gizlet-diag"),
        }
    }
}

/// Physical local analog audio output inferred from jack switch and mixer routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalAudioOutput {
    Headphones,
    Speaker,
}

/// `Playback Mux` ALSA enum setting on RK817 sound cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackMux {
    Spk,
    Hp,
    Other(String),
}

impl PlaybackMux {
    pub fn as_amixer_arg(&self) -> &str {
        match self {
            Self::Spk => "SPK",
            Self::Hp => "HP",
            Self::Other(s) => s.as_str(),
        }
    }
}

/// Parsed entry from `/proc/asound/cards`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlsaCard {
    pub index: u32,
    pub id: String,
    pub driver: String,
    pub name: String,
}

/// Parsed numeric volume & switch values from an `amixer` simple control.
#[derive(Debug, Clone, PartialEq)]
pub struct MixerVolume {
    pub value: i64,
    pub min: i64,
    pub max: i64,
    pub db: Option<f32>,
    pub switch_on: Option<bool>,
}

/// Summary of one simple control in `amixer -c <card> scontents`.
#[derive(Debug, Clone, PartialEq)]
pub struct SimpleMixerControl {
    pub name: String,
    pub items: Vec<String>,
    pub item0: Option<String>,
    pub volume: Option<MixerVolume>,
    pub switch_on: Option<bool>,
}

/// Parsed `amixer -c <card> scontents` state covering RK817 & Allwinner codecs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MixerState {
    pub playback_mux: Option<PlaybackMux>,
    pub playback_mux_items: Vec<String>,
    pub internal_speakers: Option<bool>,
    pub speaker: Option<bool>,
    pub master: Option<MixerVolume>,
    pub dac: Option<MixerVolume>,
    pub line_out: Option<MixerVolume>,
    pub headphone: Option<MixerVolume>,
    pub controls: Vec<SimpleMixerControl>,
}

/// Parses `/proc/asound/cards` entries.
pub fn parse_proc_asound_cards(raw: &str) -> Vec<AlsaCard> {
    let mut cards = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(open) = trimmed.find('[') else {
            continue;
        };
        let Some(close) = trimmed[open + 1..].find(']') else {
            continue;
        };
        let Ok(index) = trimmed[..open].trim().parse::<u32>() else {
            continue;
        };
        let id = trimmed[open + 1..open + 1 + close].trim().to_string();
        let rest = trimmed[open + 1 + close + 1..]
            .trim()
            .trim_start_matches(':')
            .trim();
        let (driver, name) = if let Some((drv, n)) = rest.split_once(" - ") {
            (drv.trim().to_string(), n.trim().to_string())
        } else {
            (String::new(), rest.to_string())
        };
        cards.push(AlsaCard {
            index,
            id,
            driver,
            name,
        });
    }
    cards
}

/// Lists ALSA sound cards from `/proc/asound/cards`.
pub fn list_cards(paths: &AudioPaths) -> Vec<AlsaCard> {
    read_optional_trimmed(&paths.asound_dir.join("cards"))
        .map(|s| parse_proc_asound_cards(&s))
        .unwrap_or_default()
}

/// Parses full `amixer -c <card> scontents` output.
pub fn parse_amixer_scontents(raw: &str) -> MixerState {
    let mut controls = Vec::new();
    let mut current: Option<SimpleMixerControl> = None;
    let mut current_min = 0_i64;
    let mut current_max = 255_i64;

    let flush = |cur: &mut Option<SimpleMixerControl>, out: &mut Vec<SimpleMixerControl>| {
        if let Some(c) = cur.take() {
            out.push(c);
        }
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Simple mixer control ") {
            flush(&mut current, &mut controls);
            current_min = 0;
            current_max = 255;
            let name = parse_amixer_control_name(rest);
            current = Some(SimpleMixerControl {
                name,
                items: Vec::new(),
                item0: None,
                volume: None,
                switch_on: None,
            });
            continue;
        }
        let Some(ctrl) = current.as_mut() else {
            continue;
        };
        let trimmed = line.trim();
        if let Some(items_str) = trimmed.strip_prefix("Items:") {
            ctrl.items = parse_quoted_items(items_str);
        } else if let Some(item0_str) = trimmed.strip_prefix("Item0:") {
            ctrl.item0 = Some(trim_quotes(item0_str));
        } else if let Some(limits) = trimmed.strip_prefix("Limits:") {
            if let Some((min, max)) = parse_limits(limits) {
                current_min = min;
                current_max = max;
            }
        } else if trimmed.starts_with("Mono:") || trimmed.starts_with("Front Left:") {
            let switch_on = parse_bracket_switch(trimmed);
            if ctrl.switch_on.is_none() {
                ctrl.switch_on = switch_on;
            }
            if let Some(val) = parse_playback_number(trimmed) {
                let db = parse_bracket_db(trimmed);
                if ctrl.volume.is_none() {
                    ctrl.volume = Some(MixerVolume {
                        value: val,
                        min: current_min,
                        max: current_max,
                        db,
                        switch_on,
                    });
                }
            }
        }
    }
    flush(&mut current, &mut controls);

    let mut state = MixerState {
        controls,
        ..MixerState::default()
    };

    for ctrl in &state.controls {
        match ctrl.name.as_str() {
            "Playback Mux" => {
                state.playback_mux_items = ctrl.items.clone();
                state.playback_mux = ctrl.item0.as_deref().map(|v| match v {
                    "SPK" => PlaybackMux::Spk,
                    "HP" => PlaybackMux::Hp,
                    other => PlaybackMux::Other(other.to_string()),
                });
            }
            "Internal Speakers" => {
                state.internal_speakers = ctrl.switch_on;
            }
            "Speaker" => {
                state.speaker = ctrl.switch_on;
            }
            "Master" => {
                state.master = ctrl.volume.clone();
            }
            "DAC" => {
                state.dac = ctrl.volume.clone();
            }
            "Line Out" => {
                state.line_out = ctrl.volume.clone();
            }
            "Headphone" => {
                state.headphone = ctrl.volume.clone();
            }
            _ => {}
        }
    }

    state
}

fn parse_amixer_control_name(rest: &str) -> String {
    let trimmed = rest.trim();
    if let Some(after_quote) = trimmed.strip_prefix('\'') {
        if let Some(end) = after_quote.find('\'') {
            return after_quote[..end].to_string();
        }
    }
    trimmed
        .split(',')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn trim_quotes(raw: &str) -> String {
    raw.trim()
        .trim_matches('\'')
        .trim_matches('"')
        .trim()
        .to_string()
}

fn parse_quoted_items(raw: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find('\'') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('\'') else {
            break;
        };
        items.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    items
}

fn parse_limits(raw: &str) -> Option<(i64, i64)> {
    let playback = raw.split("Capture").next().unwrap_or(raw);
    let mut nums = Vec::new();
    for tok in playback.split_whitespace() {
        if let Ok(n) = tok.parse::<i64>() {
            nums.push(n);
        }
    }
    if nums.len() >= 2 {
        Some((nums[0], nums[1]))
    } else {
        None
    }
}

fn parse_bracket_switch(line: &str) -> Option<bool> {
    if line.contains("[on]") {
        Some(true)
    } else if line.contains("[off]") {
        Some(false)
    } else {
        None
    }
}

fn parse_playback_number(line: &str) -> Option<i64> {
    let (_, rhs) = line.split_once(':')?;
    let rhs = rhs.trim();
    for tok in rhs.split_whitespace() {
        if tok == "Playback" {
            continue;
        }
        if let Ok(n) = tok.parse::<i64>() {
            return Some(n);
        }
        if tok.starts_with('[') {
            break;
        }
    }
    None
}

fn parse_bracket_db(line: &str) -> Option<f32> {
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            break;
        };
        let inside = after[..close].trim();
        if let Some(db) = inside
            .strip_suffix("dB")
            .and_then(|num| num.trim().parse::<f32>().ok())
        {
            return Some(db);
        }
        rest = &after[close + 1..];
    }
    None
}

/// Runs `amixer -c <card> <args...>` and returns stdout.
pub fn run_amixer(card: u32, args: &[&str]) -> io::Result<String> {
    let card_s = card.to_string();
    let mut cmd = Command::new("amixer");
    cmd.arg("-c").arg(&card_s).args(args);
    let out = crate::process::isolate_child(&mut cmd).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!(
            "amixer -c {card} {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reads and parses all simple mixer controls for `card`.
pub fn read_mixer(card: u32) -> io::Result<MixerState> {
    let raw = run_amixer(card, &["scontents"])?;
    Ok(parse_amixer_scontents(&raw))
}

/// Queries one simple mixer control via `amixer -c <card> sget <control>`.
pub fn sget_control(card: u32, control: &str) -> io::Result<String> {
    run_amixer(card, &["sget", control])
}

/// Sets `Playback Mux` (`SPK` or `HP`).
pub fn set_playback_mux(card: u32, mux: &PlaybackMux) -> io::Result<()> {
    run_amixer(card, &["sset", "Playback Mux", mux.as_amixer_arg()]).map(|_| ())
}

/// Sets a named ALSA simple mixer playback switch (`on` or `off`).
pub fn set_mixer_switch(card: u32, control: &str, on: bool) -> io::Result<()> {
    let arg = if on { "on" } else { "off" };
    run_amixer(card, &["-q", "--", "sset", control, arg]).map(|_| ())
}

/// Sets a named ALSA simple mixer integer playback volume.
pub fn set_mixer_volume(card: u32, control: &str, level: i64) -> io::Result<()> {
    let v = level.to_string();
    run_amixer(card, &["-q", "--", "sset", control, &v]).map(|_| ())
}

/// Sets R36MAX2 `Internal Speakers` external amp switch (`on` or `off`).
pub fn set_internal_speakers(card: u32, on: bool) -> io::Result<()> {
    set_mixer_switch(card, "Internal Speakers", on)
}

/// Sets `Master` playback volume (`0..=255`).
pub fn set_master_volume(card: u32, level: u8) -> io::Result<()> {
    set_mixer_volume(card, "Master", i64::from(level))
}

/// Classifies local analog output from jack switch state, ALSA mixer state, and board model.
///
/// Priority:
/// 1. Live `SW_HEADPHONE_INSERT` state (`true` -> `Headphones`, `false` -> `Speaker`).
/// 2. On amplified boards (R36MAX2, R36S V12), `Playback Mux` stays on `HP` permanently
///    while `'Internal Speakers'` gates the speaker amp, so `internal_speakers == Some(false)`
///    indicates headphones.
/// 3. On other boards (V20 / V30 / G80C), fall back to `Playback Mux`.
pub fn classify_local_output(
    jack_inserted: Option<bool>,
    mixer: &MixerState,
    board: &BoardModel,
) -> Option<LocalAudioOutput> {
    if let Some(plugged) = jack_inserted {
        return Some(if plugged {
            LocalAudioOutput::Headphones
        } else {
            LocalAudioOutput::Speaker
        });
    }
    if let Some(spk_on) = mixer.internal_speakers {
        return Some(if spk_on {
            LocalAudioOutput::Speaker
        } else {
            LocalAudioOutput::Headphones
        });
    }
    if !board.uses_external_speaker_amp() {
        if let Some(mux) = &mixer.playback_mux {
            return match mux {
                PlaybackMux::Hp => Some(LocalAudioOutput::Headphones),
                PlaybackMux::Spk => Some(LocalAudioOutput::Speaker),
                PlaybackMux::Other(_) => None,
            };
        }
    }
    None
}

/// Probes live local analog output on Linux; returns `None` on non-Linux hosts
/// or when no ALSA sound card / jack device is available.
#[cfg(target_os = "linux")]
pub fn detect_local_output() -> Option<LocalAudioOutput> {
    let paths = AudioPaths::default();
    let board = detect_board_model_from(&paths.compatible, &paths.model);
    let jack_nodes = discover_jack_nodes(&paths);
    let jack_inserted = jack_nodes
        .iter()
        .find_map(|cand| query_jack_switch_state(&cand.dev_node).ok());
    let cards = list_cards(&paths);
    let card = crate::usb_audio::onboard_card_from(&paths.asound_dir)
        .or_else(|| {
            cards
                .iter()
                .find(|c| {
                    !c.driver.eq_ignore_ascii_case("USB-Audio")
                        && !c.id.eq_ignore_ascii_case("Loopback")
                })
                .map(|c| c.index)
        })
        .or_else(|| cards.first().map(|c| c.index))
        .unwrap_or(0);
    let mixer = read_mixer(card).unwrap_or_default();

    classify_local_output(jack_inserted, &mixer, &board)
        .or_else(|| (!cards.is_empty()).then_some(LocalAudioOutput::Speaker))
}

/// Non-Linux stub returning `None` so desktop/macOS runs preserve prior behavior.
#[cfg(not(target_os = "linux"))]
pub fn detect_local_output() -> Option<LocalAudioOutput> {
    None
}

/// Candidate input event device carrying `SW_HEADPHONE_INSERT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JackDeviceCandidate {
    pub event_name: String,
    pub dev_node: PathBuf,
    pub device_name: String,
}

fn sw_mask_has_headphone_insert(hex_mask: &str) -> bool {
    // Kernel prints bitmasks as space-separated hex longs from high word to low word.
    let Some(low_word) = hex_mask.split_whitespace().last() else {
        return false;
    };
    let Ok(bits) = u64::from_str_radix(low_word.trim(), 16) else {
        return false;
    };
    (bits & (1_u64 << SW_HEADPHONE_INSERT)) != 0
}

fn jack_priority_score(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("headphone") || lower.contains("jack") {
        0
    } else if lower.contains("rk817") || lower.contains("rockchip") || lower.contains("simple-card")
    {
        1
    } else {
        2
    }
}

/// Discovers evdev `/dev/input/event*` devices reporting `SW_HEADPHONE_INSERT` (bit 2 of `SW`).
pub fn discover_jack_nodes(paths: &AudioPaths) -> Vec<JackDeviceCandidate> {
    let mut found = Vec::new();

    if let Some(raw) = read_optional_trimmed(&paths.proc_bus_input) {
        let mut name = String::new();
        let mut handlers = String::new();
        let mut sw_bits = String::new();

        let flush_block = |name: &mut String,
                           handlers: &mut String,
                           sw_bits: &mut String,
                           out: &mut Vec<JackDeviceCandidate>| {
            if sw_mask_has_headphone_insert(sw_bits) {
                if let Some(ev) = handlers.split_whitespace().find(|h| h.starts_with("event")) {
                    out.push(JackDeviceCandidate {
                        event_name: ev.to_string(),
                        dev_node: PathBuf::from(format!("/dev/input/{ev}")),
                        device_name: name.clone(),
                    });
                }
            }
            name.clear();
            handlers.clear();
            sw_bits.clear();
        };

        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                flush_block(&mut name, &mut handlers, &mut sw_bits, &mut found);
                continue;
            }
            if let Some(n) = trimmed.strip_prefix("N: Name=") {
                name = trim_quotes(n);
            } else if let Some(h) = trimmed.strip_prefix("H: Handlers=") {
                handlers = h.trim().to_string();
            } else if let Some(sw) = trimmed.strip_prefix("B: SW=") {
                sw_bits = sw.trim().to_string();
            }
        }
        flush_block(&mut name, &mut handlers, &mut sw_bits, &mut found);
    }

    // Also scan `/sys/class/input/event*/device/capabilities/sw` in case procfs omitted it.
    if let Ok(entries) = fs::read_dir(&paths.sys_input) {
        for entry in entries.flatten() {
            let ev_name = entry.file_name().to_string_lossy().into_owned();
            if !ev_name.starts_with("event") {
                continue;
            }
            if found.iter().any(|c| c.event_name == ev_name) {
                continue;
            }
            let dev_dir = entry.path().join("device");
            let Some(sw_hex) = read_optional_trimmed(&dev_dir.join("capabilities/sw")) else {
                continue;
            };
            if !sw_mask_has_headphone_insert(&sw_hex) {
                continue;
            }
            let device_name = read_optional_trimmed(&dev_dir.join("name")).unwrap_or_default();
            found.push(JackDeviceCandidate {
                dev_node: PathBuf::from(format!("/dev/input/{ev_name}")),
                event_name: ev_name,
                device_name,
            });
        }
    }

    found.sort_by(|a, b| {
        jack_priority_score(&a.device_name)
            .cmp(&jack_priority_score(&b.device_name))
            .then_with(|| a.event_name.cmp(&b.event_name))
    });
    found
}

/// Queries instantaneous `SW_HEADPHONE_INSERT` state via `EVIOCGSW`.
#[cfg(target_os = "linux")]
pub fn query_jack_switch_state(dev_node: &Path) -> io::Result<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    // EVIOCGSW(len=8): _IOR('E', 0x1b, [u8; 8]) = 0x8008_451b
    const EVIOCGSW_8: u32 = 0x8008_451b;

    let cpath = CString::new(dev_node.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in evdev path"))?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut sw_bits = [0_u8; 8];
    let rc = unsafe { libc::ioctl(fd, EVIOCGSW_8 as libc::Ioctl, sw_bits.as_mut_ptr()) };
    let err = io::Error::last_os_error();
    unsafe {
        libc::close(fd);
    }
    if rc < 0 {
        return Err(err);
    }
    let byte_idx = usize::from(SW_HEADPHONE_INSERT / 8);
    let bit_mask = 1_u8 << (SW_HEADPHONE_INSERT % 8);
    Ok((sw_bits[byte_idx] & bit_mask) != 0)
}

#[cfg(not(target_os = "linux"))]
pub fn query_jack_switch_state(_dev_node: &Path) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "evdev jack query is Linux-only",
    ))
}

#[derive(Debug)]
struct JackSharedState {
    inserted: AtomicBool,
    transitions: AtomicU64,
    active: AtomicBool,
}

/// Non-blocking background listener tracking `SW_HEADPHONE_INSERT` and plug/unplug transitions.
#[derive(Debug)]
pub struct JackListener {
    device: JackDeviceCandidate,
    shared: Arc<JackSharedState>,
    #[cfg(target_os = "linux")]
    wake_write_fd: libc::c_int,
    join: Option<JoinHandle<()>>,
}

impl JackListener {
    /// Starts watching the highest-priority `SW_HEADPHONE_INSERT` input node.
    #[cfg(target_os = "linux")]
    pub fn start(paths: &AudioPaths) -> io::Result<Self> {
        let candidates = discover_jack_nodes(paths);
        let cand = candidates.into_iter().next().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no SW_HEADPHONE_INSERT input device found",
            )
        })?;
        Self::start_on(cand)
    }

    /// Starts watching a specific candidate input node.
    #[cfg(target_os = "linux")]
    pub fn start_on(cand: JackDeviceCandidate) -> io::Result<Self> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let initial = query_jack_switch_state(&cand.dev_node)?;
        let cpath = CString::new(cand.dev_node.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in evdev path"))?;
        let ev_fd = unsafe {
            libc::open(
                cpath.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if ev_fd < 0 {
            return Err(io::Error::last_os_error());
        }

        let mut pipe_fds = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(ev_fd);
            }
            return Err(err);
        }
        let wake_read_fd = pipe_fds[0];
        let wake_write_fd = pipe_fds[1];

        let shared = Arc::new(JackSharedState {
            inserted: AtomicBool::new(initial),
            transitions: AtomicU64::new(0),
            active: AtomicBool::new(true),
        });
        let thread_shared = Arc::clone(&shared);

        let join = thread::Builder::new()
            .name("diag-jack".into())
            .spawn(move || jack_poll_loop(ev_fd, wake_read_fd, &thread_shared))
            .inspect_err(|_| unsafe {
                libc::close(ev_fd);
                libc::close(wake_read_fd);
                libc::close(wake_write_fd);
            })?;

        Ok(Self {
            device: cand,
            shared,
            wake_write_fd,
            join: Some(join),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn start(_paths: &AudioPaths) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "evdev jack listener is Linux-only",
        ))
    }

    /// Creates an inactive synthetic listener for unit tests or non-Linux callers.
    pub fn placeholder(inserted: bool) -> Self {
        Self {
            device: JackDeviceCandidate {
                event_name: "placeholder".into(),
                dev_node: PathBuf::new(),
                device_name: "Simulated".into(),
            },
            shared: Arc::new(JackSharedState {
                inserted: AtomicBool::new(inserted),
                transitions: AtomicU64::new(0),
                active: AtomicBool::new(false),
            }),
            #[cfg(target_os = "linux")]
            wake_write_fd: -1,
            join: None,
        }
    }

    /// Current headphone jack insertion state (`true` = plugged in).
    pub fn is_inserted(&self) -> bool {
        self.shared.inserted.load(Ordering::Relaxed)
    }

    /// Number of observed plug/unplug state transitions since start.
    pub fn transitions(&self) -> u64 {
        self.shared.transitions.load(Ordering::Relaxed)
    }

    /// Whether background evdev monitoring is currently running.
    pub fn is_active(&self) -> bool {
        self.shared.active.load(Ordering::Relaxed)
    }

    /// Candidate evdev device being watched.
    pub fn device(&self) -> &JackDeviceCandidate {
        &self.device
    }

    /// Stops background listener cleanly without waiting for another jack event.
    pub fn stop(&mut self) {
        self.shared.active.store(false, Ordering::Relaxed);
        #[cfg(target_os = "linux")]
        if self.wake_write_fd >= 0 {
            let byte = [1_u8; 1];
            unsafe {
                libc::write(self.wake_write_fd, byte.as_ptr().cast(), 1);
                libc::close(self.wake_write_fd);
            }
            self.wake_write_fd = -1;
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for JackListener {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "linux")]
fn jack_poll_loop(ev_fd: libc::c_int, wake_read_fd: libc::c_int, shared: &JackSharedState) {
    let mut fds = [
        libc::pollfd {
            fd: ev_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake_read_fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let ev_size = std::mem::size_of::<libc::input_event>();
    let mut ev: libc::input_event = unsafe { std::mem::zeroed() };

    while shared.active.load(Ordering::Relaxed) {
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (fds[1].revents & (libc::POLLIN | libc::POLLHUP)) != 0 {
            break;
        }
        if (fds[0].revents & libc::POLLIN) != 0 {
            loop {
                let n = unsafe {
                    libc::read(ev_fd, (&mut ev as *mut libc::input_event).cast(), ev_size)
                };
                if n as usize != ev_size {
                    break;
                }
                if ev.type_ == EV_SW && ev.code == SW_HEADPHONE_INSERT {
                    let now_plugged = ev.value != 0;
                    let prev = shared.inserted.swap(now_plugged, Ordering::Relaxed);
                    if prev != now_plugged {
                        shared.transitions.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            break;
        }
    }

    shared.active.store(false, Ordering::Relaxed);
    unsafe {
        libc::close(ev_fd);
        libc::close(wake_read_fd);
    }
}

// ---------------------------------------------------------------------------
// Linux GPIO cdev v2 ABI structs (`<uapi/linux/gpio.h>` verified for aarch64)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
const GPIO_V2_LINE_FLAG_INPUT: u64 = 1 << 2;
#[cfg(target_os = "linux")]
const GPIO_V2_LINE_FLAG_OUTPUT: u64 = 1 << 3;
#[cfg(target_os = "linux")]
const GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES: u32 = 2;

#[cfg(target_os = "linux")]
const GPIO_V2_GET_LINE_IOCTL: u32 = 0xC250_B407;
#[cfg(target_os = "linux")]
const GPIO_V2_LINE_GET_VALUES_IOCTL: u32 = 0xC010_B40E;
#[cfg(target_os = "linux")]
const GPIO_V2_LINE_SET_VALUES_IOCTL: u32 = 0xC010_B40F;

#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
struct GpioV2LineConfigAttribute {
    id: u32,
    padding: u32,
    value: u64,
    mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
struct GpioV2LineConfig {
    flags: u64,
    num_attrs: u32,
    padding: [u32; 5],
    attrs: [GpioV2LineConfigAttribute; 10],
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct GpioV2LineRequest {
    offsets: [u32; 64],
    consumer: [u8; 32],
    config: GpioV2LineConfig,
    num_lines: u32,
    event_buffer_size: u32,
    padding: [u32; 5],
    fd: i32,
}

impl Default for GpioV2LineRequest {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
struct GpioV2LineValues {
    bits: u64,
    mask: u64,
}

const _: () = assert!(std::mem::size_of::<GpioV2LineConfigAttribute>() == 24);
const _: () = assert!(std::mem::size_of::<GpioV2LineConfig>() == 272);
const _: () = assert!(std::mem::size_of::<GpioV2LineRequest>() == 592);
const _: () = assert!(std::mem::size_of::<GpioV2LineValues>() == 16);

/// Owned Linux GPIO cdev v2 line request handle that releases hardware control on `Drop`.
#[derive(Debug)]
pub struct GpioLineHandle {
    bank: u32,
    offset: u32,
    #[cfg(target_os = "linux")]
    line_fd: libc::c_int,
    current_high: bool,
}

impl GpioLineHandle {
    /// Requests a single GPIO line in output mode using GPIO cdev v2 ioctls.
    ///
    /// Note: if a kernel driver (such as `'Internal Speakers'` on R36MAX2) currently owns
    /// the GPIO, Linux returns `EBUSY` (`Resource busy`).
    #[cfg(target_os = "linux")]
    pub fn request_output(
        bank: u32,
        offset: u32,
        initial_high: bool,
        consumer: &str,
    ) -> io::Result<Self> {
        use std::ffi::CString;

        let path = super::gpiochip_dev_path(bank);
        let cpath = CString::new(path)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in gpiochip path"))?;
        let chip_fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if chip_fd < 0 {
            return Err(io::Error::last_os_error());
        }

        let mut req = GpioV2LineRequest::default();
        req.offsets[0] = offset;
        req.num_lines = 1;
        let bytes = consumer.as_bytes();
        let copy_len = bytes.len().min(req.consumer.len() - 1);
        req.consumer[..copy_len].copy_from_slice(&bytes[..copy_len]);
        req.config.flags = GPIO_V2_LINE_FLAG_OUTPUT;
        req.config.num_attrs = 1;
        req.config.attrs[0] = GpioV2LineConfigAttribute {
            id: GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES,
            padding: 0,
            value: u64::from(initial_high),
            mask: 1,
        };

        #[allow(clippy::cast_possible_wrap)]
        let rc = unsafe { libc::ioctl(chip_fd, GPIO_V2_GET_LINE_IOCTL as libc::Ioctl, &mut req) };
        let err = io::Error::last_os_error();
        unsafe {
            libc::close(chip_fd);
        }
        if rc < 0 {
            return Err(err);
        }
        if req.fd < 0 {
            return Err(io::Error::other(
                "GPIO_V2_GET_LINE_IOCTL returned invalid fd",
            ));
        }

        Ok(Self {
            bank,
            offset,
            line_fd: req.fd,
            current_high: initial_high,
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn request_output(
        _bank: u32,
        _offset: u32,
        _initial_high: bool,
        _consumer: &str,
    ) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GPIO cdev v2 control is Linux-only",
        ))
    }

    /// Updates output level via `GPIO_V2_LINE_SET_VALUES_IOCTL`.
    #[cfg(target_os = "linux")]
    pub fn set_value(&mut self, high: bool) -> io::Result<()> {
        let mut vals = GpioV2LineValues {
            bits: u64::from(high),
            mask: 1,
        };
        #[allow(clippy::cast_possible_wrap)]
        let rc = unsafe {
            libc::ioctl(
                self.line_fd,
                GPIO_V2_LINE_SET_VALUES_IOCTL as libc::Ioctl,
                &mut vals,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        self.current_high = high;
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    pub fn set_value(&mut self, _high: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GPIO cdev v2 control is Linux-only",
        ))
    }

    /// Reads line level via `GPIO_V2_LINE_GET_VALUES_IOCTL`.
    #[cfg(target_os = "linux")]
    pub fn get_value(&self) -> io::Result<bool> {
        let mut vals = GpioV2LineValues { bits: 0, mask: 1 };
        #[allow(clippy::cast_possible_wrap)]
        let rc = unsafe {
            libc::ioctl(
                self.line_fd,
                GPIO_V2_LINE_GET_VALUES_IOCTL as libc::Ioctl,
                &mut vals,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((vals.bits & 1) != 0)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn get_value(&self) -> io::Result<bool> {
        Ok(self.current_high)
    }

    pub fn bank(&self) -> u32 {
        self.bank
    }

    pub fn offset(&self) -> u32 {
        self.offset
    }

    pub fn current_high(&self) -> bool {
        self.current_high
    }

    /// Reads one unowned GPIO line temporarily in input mode via cdev v2 ioctls.
    #[cfg(target_os = "linux")]
    pub fn read_unowned_input(bank: u32, offset: u32, consumer: &str) -> io::Result<bool> {
        use std::ffi::CString;

        let path = super::gpiochip_dev_path(bank);
        let cpath = CString::new(path)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in gpiochip path"))?;
        let chip_fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if chip_fd < 0 {
            return Err(io::Error::last_os_error());
        }

        let mut req = GpioV2LineRequest::default();
        req.offsets[0] = offset;
        req.num_lines = 1;
        let bytes = consumer.as_bytes();
        let copy_len = bytes.len().min(req.consumer.len() - 1);
        req.consumer[..copy_len].copy_from_slice(&bytes[..copy_len]);
        req.config.flags = GPIO_V2_LINE_FLAG_INPUT;

        #[allow(clippy::cast_possible_wrap)]
        let rc = unsafe { libc::ioctl(chip_fd, GPIO_V2_GET_LINE_IOCTL as libc::Ioctl, &mut req) };
        let req_err = io::Error::last_os_error();
        unsafe {
            libc::close(chip_fd);
        }
        if rc < 0 {
            return Err(req_err);
        }

        let handle = Self {
            bank,
            offset,
            line_fd: req.fd,
            current_high: false,
        };
        handle.get_value()
    }

    #[cfg(not(target_os = "linux"))]
    pub fn read_unowned_input(_bank: u32, _offset: u32, _consumer: &str) -> io::Result<bool> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GPIO cdev v2 control is Linux-only",
        ))
    }
}

impl Drop for GpioLineHandle {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if self.line_fd >= 0 {
            unsafe {
                libc::close(self.line_fd);
            }
            self.line_fd = -1;
        }
    }
}

// ---------------------------------------------------------------------------
// Clock summary, PCM status, RK817 regmap, pmdown_time & audio-jack service
// ---------------------------------------------------------------------------

/// Entry parsed from `/sys/kernel/debug/clk/clk_summary`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockSummaryEntry {
    pub name: String,
    pub enable_cnt: u32,
    pub prepare_cnt: u32,
    pub rate_hz: u64,
}

/// Extracts `clk_i2s1_out` rate and enable count from `clk_summary`, adapting to kernel columns.
pub fn parse_clk_i2s1_out(summary: &str) -> Option<ClockSummaryEntry> {
    parse_named_clock(summary, &["clk_i2s1_out"])
}

/// Extracts the primary onboard audio clock across RK3326, RK3566, H700, and A133.
pub fn parse_audio_clock(summary: &str) -> Option<ClockSummaryEntry> {
    parse_named_clock(
        summary,
        &[
            "clk_i2s1_out",
            "clk_i2s1_8ch_tx",
            "clk_i2s0_8ch_tx",
            "mclk_i2s1_8ch_tx",
            "audio-codec-dac",
            "codec-dac",
            "audio-codec",
            "bus-audio-codec",
            "pll-audio0-div2",
            "pll-audio-4x",
            "pll-audio",
        ],
    )
}

fn parse_named_clock(summary: &str, candidates: &[&str]) -> Option<ClockSummaryEntry> {
    let mut enable_idx = 1_usize;
    let mut prepare_idx = 2_usize;
    let mut rate_idx = 3_usize;
    let mut best: Option<(usize, ClockSummaryEntry)> = None;

    for line in summary.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("clock") {
            let cols: Vec<&str> = trimmed.split_whitespace().collect();
            if let Some(pos) = cols.iter().position(|&c| c == "enable_cnt") {
                enable_idx = pos;
            }
            if let Some(pos) = cols.iter().position(|&c| c == "prepare_cnt") {
                prepare_idx = pos;
            }
            if let Some(pos) = cols.iter().position(|&c| c == "rate") {
                rate_idx = pos;
            }
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        let Some(&name) = cols.first() else {
            continue;
        };
        let Some(prio) = candidates.iter().position(|&c| c == name) else {
            continue;
        };
        if best.as_ref().is_some_and(|(bp, _)| *bp <= prio) {
            continue;
        }
        if let (Some(en), Some(pr), Some(rate)) = (
            cols.get(enable_idx).and_then(|s| s.parse::<u32>().ok()),
            cols.get(prepare_idx).and_then(|s| s.parse::<u32>().ok()),
            cols.get(rate_idx).and_then(|s| s.parse::<u64>().ok()),
        ) {
            best = Some((
                prio,
                ClockSummaryEntry {
                    name: name.to_string(),
                    enable_cnt: en,
                    prepare_cnt: pr,
                    rate_hz: rate,
                },
            ));
            if prio == 0 {
                break;
            }
        }
    }
    best.map(|(_, entry)| entry)
}

/// Parsed ALSA `/proc/asound/cardN/pcm0p/sub0/status` + `hw_params`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PcmSubstreamInfo {
    pub state: String,
    pub format: Option<String>,
    pub channels: Option<u32>,
    pub rate_hz: Option<u32>,
    pub period_size: Option<u32>,
    pub buffer_size: Option<u32>,
    pub raw_status: String,
    pub raw_hw_params: String,
}

/// Parses ALSA PCM `status` and `hw_params` text.
pub fn parse_pcm_status(status: &str, hw_params: &str) -> PcmSubstreamInfo {
    let status_trimmed = status.trim().to_string();
    let hw_trimmed = hw_params.trim().to_string();
    let mut info = PcmSubstreamInfo {
        state: if status_trimmed.eq_ignore_ascii_case("closed") {
            "closed".to_string()
        } else {
            String::new()
        },
        raw_status: status_trimmed.clone(),
        raw_hw_params: hw_trimmed.clone(),
        ..PcmSubstreamInfo::default()
    };

    for line in status_trimmed.lines().chain(hw_trimmed.lines()) {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "state" => info.state = val.to_string(),
            "format" if info.format.is_none() => info.format = Some(val.to_string()),
            "channels" if info.channels.is_none() => {
                info.channels = val.split_whitespace().next().and_then(|s| s.parse().ok());
            }
            "rate" if info.rate_hz.is_none() => {
                info.rate_hz = val.split_whitespace().next().and_then(|s| s.parse().ok());
            }
            "period_size" if info.period_size.is_none() => {
                info.period_size = val.split_whitespace().next().and_then(|s| s.parse().ok());
            }
            "buffer_size" if info.buffer_size.is_none() => {
                info.buffer_size = val.split_whitespace().next().and_then(|s| s.parse().ok());
            }
            _ => {}
        }
    }

    if info.state.is_empty() {
        info.state = if status_trimmed.is_empty() {
            "unavailable".to_string()
        } else {
            status_trimmed
                .lines()
                .next()
                .unwrap_or("unknown")
                .to_string()
        };
    }
    info
}

/// Returns a concise RK817 codec register name for `0x12..=0x4f`.
pub fn rk817_reg_name(reg: u8) -> &'static str {
    match reg {
        0x12 => "DTOP_VUCTL",
        0x13 => "DTOP_VUCTIME",
        0x14 => "DTOP_LPT_SRST",
        0x15 => "DTOP_DIGEN_CLKE",
        0x16 => "AREF_RTCFG0",
        0x17 => "AREF_RTCFG1",
        0x18..=0x1f => "AADC_CFG",
        0x20..=0x2d => "DADC_FILT",
        0x2e => "ADAC_CFG0",
        0x2f => "ADAC_CFG1",
        0x30 => "DDAC_POPD_DACST",
        0x31 => "DDAC_VOLL",
        0x32 => "DDAC_VOLR",
        0x33 => "DDAC_VUCTL",
        0x34 => "DDAC_VUCTIME",
        0x35 => "DDAC_SR_LMT0",
        0x36 => "DDAC_SR_LMT1",
        0x37 => "DDAC_SR_LMT2",
        0x38 => "DDAC_MUTE_MIXCTL",
        0x39..=0x3a => "DDAC_MIX",
        0x3b => "AHP_ANTI0",
        0x3c => "AHP_ANTI1",
        0x3d => "AHP_CFG0",
        0x3e => "AHP_CFG1",
        0x3f => "AHP_CP",
        0x40 => "ACLASSD_CFG1",
        0x41 => "ACLASSD_CFG2",
        0x42 => "APLL_CFG0",
        0x43 => "APLL_CFG1",
        0x44 => "APLL_CFG2",
        0x45 => "APLL_CFG3",
        0x46 => "APLL_CFG4",
        0x47 => "APLL_CFG5",
        0x48 => "DI2S_CKM",
        0x49 => "DI2S_RSD",
        0x4a => "DI2S_RXCR1",
        0x4b => "DI2S_RXCR2",
        0x4c => "DI2S_RXCMD_TSD",
        0x4d => "DI2S_TXCR1",
        0x4e => "DI2S_TXCR2",
        0x4f => "DI2S_TXCR3_TXCMD",
        _ => "RK817_REG",
    }
}

/// Parsed RK817 codec register dump covering `0x12..=0x4f`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rk817Regmap {
    pub source_path: Option<PathBuf>,
    pub registers: BTreeMap<u8, u8>,
}

/// High-level functional summary decoded from RK817 codec registers `0x12..=0x4f`.
#[derive(Debug, Clone, PartialEq)]
pub struct Rk817Summary {
    pub dtop_digen_0x15: Option<u8>,
    pub apll_cfg5_0x47: Option<u8>,
    pub ddac_popd_0x30: Option<u8>,
    pub ddac_voll_0x31: Option<u8>,
    pub ddac_volr_0x32: Option<u8>,
    pub ddac_mute_0x38: Option<u8>,
    pub ahp_cfg0_0x3d: Option<u8>,
    pub ahp_cfg1_0x3e: Option<u8>,
    pub ahp_cp_0x3f: Option<u8>,
    pub aclassd_cfg1_0x40: Option<u8>,
    pub aclassd_cfg2_0x41: Option<u8>,
    pub dac_voll_db: Option<f32>,
    pub dac_volr_db: Option<f32>,
}

impl Rk817Regmap {
    /// Decodes key codec block registers (`APLL`, `DAC`, `HP`, `SPK`, `0x15`, `0x3d`, `0x47`).
    pub fn summarize(&self) -> Rk817Summary {
        let g = |addr: u8| self.registers.get(&addr).copied();
        let vol_l = g(0x31);
        let vol_r = g(0x32);
        Rk817Summary {
            dtop_digen_0x15: g(0x15),
            apll_cfg5_0x47: g(0x47),
            ddac_popd_0x30: g(0x30),
            ddac_voll_0x31: vol_l,
            ddac_volr_0x32: vol_r,
            ddac_mute_0x38: g(0x38),
            ahp_cfg0_0x3d: g(0x3d),
            ahp_cfg1_0x3e: g(0x3e),
            ahp_cp_0x3f: g(0x3f),
            aclassd_cfg1_0x40: g(0x40),
            aclassd_cfg2_0x41: g(0x41),
            dac_voll_db: vol_l.map(|v| -0.375 * f32::from(v)),
            dac_volr_db: vol_r.map(|v| -0.375 * f32::from(v)),
        }
    }

    /// Formats `0x12..=0x4f` registers as aligned hex lines for snapshot logs.
    pub fn format_range_0x12_0x4f(&self) -> String {
        let mut out = String::new();
        for addr in 0x12_u8..=0x4f_u8 {
            if let Some(val) = self.registers.get(&addr) {
                let _ = writeln!(
                    out,
                    "0x{addr:02x} ({:<16}) = 0x{val:02x}",
                    rk817_reg_name(addr)
                );
            }
        }
        out
    }
}

/// Parses debugfs `regmap/*/registers` (`12: 04` / `0012: 04` / `0x12: 0x04`) into `0x12..=0x4f`.
pub fn parse_rk817_registers(raw: &str, source_path: Option<PathBuf>) -> Rk817Regmap {
    let mut registers = BTreeMap::new();
    for line in raw.lines() {
        let Some((addr_s, val_s)) = line.split_once(':') else {
            continue;
        };
        let addr_clean = addr_s
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X");
        let val_clean = val_s
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X");
        if let (Ok(addr), Ok(val)) = (
            u16::from_str_radix(addr_clean, 16),
            u16::from_str_radix(val_clean, 16),
        ) {
            if (0x12..=0x4f).contains(&addr) && val <= 0xff {
                registers.insert(addr as u8, val as u8);
            }
        }
    }
    Rk817Regmap {
        source_path,
        registers,
    }
}

/// Discovers and reads RK817 codec regmap under `/sys/kernel/debug/regmap/*-0020*/registers`.
pub fn read_rk817_regmap(paths: &AudioPaths) -> Option<Rk817Regmap> {
    let entries = fs::read_dir(&paths.regmap_dir).ok()?;
    let mut candidates: Vec<(u8, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.contains("-0020") {
            continue;
        }
        let reg_file = entry.path().join("registers");
        if reg_file.is_file() {
            let prio = if name == "0-0020" || name.starts_with("0-0020.") {
                0
            } else if name.contains("rk817") || name.contains("codec") {
                1
            } else {
                2
            };
            candidates.push((prio, reg_file));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, path) in candidates {
        if let Ok(raw) = fs::read_to_string(&path) {
            let map = parse_rk817_registers(&raw, Some(path));
            if !map.registers.is_empty() {
                return Some(map);
            }
        }
    }
    None
}

fn sorted_real_subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            // Use `file_type()` (`lstat`) so sysfs symlinks like `subsystem` or
            // `driver` are never traversed into recursive trees.
            let is_real_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
            is_real_dir.then(|| entry.path())
        })
        .collect();
    subdirs.sort();
    subdirs
}

fn push_pmdown_if_file(candidate: PathBuf, seen: &mut HashSet<PathBuf>, out: &mut Vec<PathBuf>) {
    if !candidate.is_file() {
        return;
    }
    let key = fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
    if seen.insert(key) {
        out.push(candidate);
    }
}

fn collect_card_device_pmdown(
    card_dir: &Path,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let device_dir = card_dir.join("device");
    if !device_dir.is_dir() {
        return;
    }
    push_pmdown_if_file(device_dir.join("pmdown_time"), seen, out);
    for child in sorted_real_subdirs(&device_dir) {
        push_pmdown_if_file(child.join("pmdown_time"), seen, out);
    }
}

/// Discovers active ASoC PCM link / sound device `pmdown_time` sysfs attributes
/// in priority order, deduplicating symlinked sysfs paths canonically:
/// 1. `<sound_class_dir>/card<card>/device/pmdown_time` and direct child link dirs.
/// 2. Any other `<sound_class_dir>/card*/device/` link dirs.
/// 3. `<platform_devices_dir>/*/pmdown_time` and `<platform_devices_dir>/*/*/pmdown_time`.
pub fn discover_pmdown_time_paths(paths: &AudioPaths, card: u32) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    collect_card_device_pmdown(
        &paths.sound_class_dir.join(format!("card{card}")),
        &mut seen,
        &mut out,
    );

    if let Ok(entries) = fs::read_dir(&paths.sound_class_dir) {
        let mut cards: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                (s.starts_with("card") && entry.path().is_dir()).then(|| entry.path())
            })
            .collect();
        cards.sort();
        for card_dir in cards {
            collect_card_device_pmdown(&card_dir, &mut seen, &mut out);
        }
    }

    for dev_dir in sorted_real_subdirs(&paths.platform_devices_dir) {
        push_pmdown_if_file(dev_dir.join("pmdown_time"), &mut seen, &mut out);
        for child_dir in sorted_real_subdirs(&dev_dir) {
            push_pmdown_if_file(child_dir.join("pmdown_time"), &mut seen, &mut out);
        }
    }

    out
}

/// Reads the active ASoC link `pmdown_time` for `card` (ms), falling back to
/// `/sys/module/snd_soc_core/parameters/pmdown_time` when no link attribute exists.
pub fn read_pmdown_time_for_card(paths: &AudioPaths, card: u32) -> Option<i32> {
    for path in discover_pmdown_time_paths(paths, card) {
        if let Some(ms) = read_optional_trimmed(&path).and_then(|s| s.parse::<i32>().ok()) {
            return Some(ms);
        }
    }
    read_optional_trimmed(&paths.pmdown_time)?
        .parse::<i32>()
        .ok()
}

/// Reads card 0 link-level `pmdown_time` (or module parameter fallback) in milliseconds.
pub fn read_pmdown_time(paths: &AudioPaths) -> Option<i32> {
    read_pmdown_time_for_card(paths, 0)
}

/// Writes active ASoC link `pmdown_time` attributes for `card`, mirroring to
/// `/sys/module/snd_soc_core/parameters/pmdown_time` when present, or writes
/// the module parameter directly if no link attributes exist.
pub fn write_pmdown_time_for_card(paths: &AudioPaths, card: u32, ms: i32) -> io::Result<()> {
    let val = ms.to_string();
    let link_paths = discover_pmdown_time_paths(paths, card);
    if link_paths.is_empty() {
        return write_sysfs(&paths.pmdown_time, &val);
    }

    let mut first_err = None;
    let mut wrote = 0_usize;
    for path in &link_paths {
        match write_sysfs(path, &val) {
            Ok(()) => wrote += 1,
            Err(err) if first_err.is_none() => first_err = Some(err),
            Err(_) => {}
        }
    }
    if paths.pmdown_time.is_file() {
        let _ = write_sysfs(&paths.pmdown_time, &val);
    }
    if wrote == 0 {
        if let Some(err) = first_err {
            return Err(err);
        }
    }
    Ok(())
}

/// Writes card 0 link-level `pmdown_time` (and fallback module parameter).
pub fn write_pmdown_time(paths: &AudioPaths, ms: i32) -> io::Result<()> {
    write_pmdown_time_for_card(paths, 0, ms)
}

/// Queries whether `gizlet-audio-jack.service` is currently active.
#[cfg(target_os = "linux")]
pub fn is_jack_service_active() -> Option<bool> {
    let mut cmd = Command::new("systemctl");
    cmd.args(["is-active", "--quiet", AUDIO_JACK_SERVICE]);
    let out = crate::process::isolate_child(&mut cmd)
        .output()
        .ok()?;
    Some(out.status.success())
}

#[cfg(not(target_os = "linux"))]
pub fn is_jack_service_active() -> Option<bool> {
    None
}

/// Stops or starts `gizlet-audio-jack.service`.
#[cfg(target_os = "linux")]
pub fn set_jack_service_running(running: bool) -> io::Result<()> {
    let verb = if running { "start" } else { "stop" };
    let mut cmd = Command::new("systemctl");
    cmd.args([verb, AUDIO_JACK_SERVICE]);
    let out = crate::process::isolate_child(&mut cmd).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!(
            "systemctl {verb} {AUDIO_JACK_SERVICE} failed: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn set_jack_service_running(_running: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "systemd control is Linux-only",
    ))
}

// ---------------------------------------------------------------------------
// PCM Test Pattern & Pop-Click WAV Synthesizer + Non-Blocking aplay Runner
// ---------------------------------------------------------------------------

/// Selectable diagnostic PCM test waveform / pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestPattern {
    Sine1kHz,
    Sine440Hz,
    DoReMi,
    ConfirmChime,
    PowerCutClicks5x,
    Max2PopRepro,
    Silence5s,
    LeftChannel,
    RightChannel,
    ContinuousTone,
    DualToneLoud,
}

impl TestPattern {
    pub const ALL: &'static [Self] = &[
        Self::Sine1kHz,
        Self::Sine440Hz,
        Self::DoReMi,
        Self::ConfirmChime,
        Self::PowerCutClicks5x,
        Self::Max2PopRepro,
        Self::Silence5s,
        Self::LeftChannel,
        Self::RightChannel,
        Self::ContinuousTone,
        Self::DualToneLoud,
    ];
}

/// Supported diagnostic ALSA playback sample rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleRate {
    Hz48000,
    Hz44100,
    Hz32000,
    Hz22050,
    Hz16000,
}

impl SampleRate {
    pub const ALL: &'static [Self] = &[
        Self::Hz48000,
        Self::Hz44100,
        Self::Hz32000,
        Self::Hz22050,
        Self::Hz16000,
    ];

    pub const fn as_hz(self) -> u32 {
        match self {
            Self::Hz48000 => 48_000,
            Self::Hz44100 => 44_100,
            Self::Hz32000 => 32_000,
            Self::Hz22050 => 22_050,
            Self::Hz16000 => 16_000,
        }
    }
}

/// Target ALSA PCM device passed to `aplay -D`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlsaDevice {
    PlugHw0_0,
    Hw0_0,
    Default,
}

impl AlsaDevice {
    pub const ALL: &'static [Self] = &[Self::PlugHw0_0, Self::Hw0_0, Self::Default];

    pub const fn as_aplay_arg(self) -> &'static str {
        match self {
            Self::PlugHw0_0 => "plughw:0,0",
            Self::Hw0_0 => "hw:0,0",
            Self::Default => "default",
        }
    }

    pub fn as_aplay_arg_for_card(self, card: u32) -> String {
        match self {
            Self::PlugHw0_0 => format!("plughw:{card},0"),
            Self::Hw0_0 => format!("hw:{card},0"),
            Self::Default => "default".to_string(),
        }
    }
}

/// Parameters controlling in-memory PCM synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SynthOptions {
    pub sample_rate: SampleRate,
    /// Leading silent pre-warm duration in milliseconds (`0` or `150` ms typical).
    pub prewarm_ms: u32,
}

impl Default for SynthOptions {
    fn default() -> Self {
        Self {
            sample_rate: SampleRate::Hz48000,
            prewarm_ms: 0,
        }
    }
}

/// Parameters for reproducing the Max2 speaker POP click (`Max2PopRepro`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopReproConfig {
    /// Number of rapid open/close PCM playback cycles.
    pub cycles: u32,
    /// Pause between PCM close and next PCM open (ms), tested against `pmdown_time`.
    pub inter_cycle_gap_ms: u64,
    /// If true, toggles `'Internal Speakers'` off/on around each gap to compare amp gating.
    pub toggle_internal_speakers: bool,
    pub alsa_device: AlsaDevice,
    pub synth: SynthOptions,
}

impl Default for PopReproConfig {
    fn default() -> Self {
        Self {
            cycles: 4,
            inter_cycle_gap_ms: 350,
            toggle_internal_speakers: false,
            alsa_device: AlsaDevice::PlugHw0_0,
            synth: SynthOptions::default(),
        }
    }
}

/// Generates stereo 16-bit signed PCM frames `(left, right)` for a [`TestPattern`].
pub fn synthesize_stereo_frames(pattern: TestPattern, opts: SynthOptions) -> Vec<(i16, i16)> {
    let sr = opts.sample_rate.as_hz();
    let prewarm_frames = (u64::from(sr) * u64::from(opts.prewarm_ms) / 1000) as usize;
    let mut frames = vec![(0_i16, 0_i16); prewarm_frames];

    match pattern {
        TestPattern::Sine1kHz => append_sine(&mut frames, sr, 1000.0, 2.0, 0.35, true, true, true),
        TestPattern::Sine440Hz => append_sine(&mut frames, sr, 440.0, 2.0, 0.35, true, true, true),
        TestPattern::DoReMi => {
            const NOTES: &[f32] = &[
                261.63, 293.66, 329.63, 349.23, 392.00, 440.00, 493.88, 523.25,
            ];
            for &freq in NOTES {
                append_sine(&mut frames, sr, freq, 0.22, 0.35, true, true, true);
                append_silence(&mut frames, sr, 0.03);
            }
        }
        TestPattern::ConfirmChime => {
            append_sine(&mut frames, sr, 587.33, 0.12, 0.35, true, true, true);
            append_silence(&mut frames, sr, 0.02);
            append_sine(&mut frames, sr, 880.00, 0.20, 0.35, true, true, true);
        }
        TestPattern::PowerCutClicks5x => {
            // Five hard-edged pulses separated by silence to stress DC/amp step response.
            for _ in 0..5 {
                append_hard_pulse(&mut frames, sr, 0.015, 0.55);
                append_silence(&mut frames, sr, 0.28);
            }
        }
        TestPattern::Max2PopRepro => {
            // Short PCM burst designed for rapid open/close DAPM pmdown testing.
            append_sine(&mut frames, sr, 660.0, 0.08, 0.30, true, true, false);
        }
        TestPattern::Silence5s => append_silence(&mut frames, sr, 5.0),
        TestPattern::LeftChannel => {
            append_sine(&mut frames, sr, 1000.0, 2.0, 0.40, true, false, true);
        }
        TestPattern::RightChannel => {
            append_sine(&mut frames, sr, 1000.0, 2.0, 0.40, false, true, true);
        }
        TestPattern::ContinuousTone => {
            append_sine(&mut frames, sr, 1000.0, 30.0, 0.30, true, true, true);
        }
        TestPattern::DualToneLoud => {
            // 250 Hz + 1 kHz stereo dual-tone at -1 dBFS peak (~0.89) to expose
            // speaker cone clipping and amp overload quickly while tuning.
            append_dual_tone(&mut frames, sr, 250.0, 1000.0, 3.0, 0.445);
        }
    }

    frames
}

/// Encodes stereo `(left, right)` `i16` frames into a canonical 44-byte-header PCM WAV buffer.
pub fn encode_stereo_wav(sample_rate_hz: u32, frames: &[(i16, i16)]) -> Vec<u8> {
    let data_bytes = (frames.len() * 4) as u32;
    let riff_size = 36_u32.saturating_add(data_bytes);
    let byte_rate = sample_rate_hz.saturating_mul(4);

    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16_u32.to_le_bytes()); // PCM fmt chunk length
    buf.extend_from_slice(&1_u16.to_le_bytes()); // PCM format = 1
    buf.extend_from_slice(&2_u16.to_le_bytes()); // 2 channels (compatible with hw:0,0)
    buf.extend_from_slice(&sample_rate_hz.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&4_u16.to_le_bytes()); // block_align = 2ch * 2B
    buf.extend_from_slice(&16_u16.to_le_bytes()); // bits_per_sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &(l, r) in frames {
        buf.extend_from_slice(&l.to_le_bytes());
        buf.extend_from_slice(&r.to_le_bytes());
    }
    buf
}

/// Synthesizes a ready-to-play 16-bit stereo WAV byte buffer for `pattern`.
pub fn generate_wav(pattern: TestPattern, opts: SynthOptions) -> Vec<u8> {
    let frames = synthesize_stereo_frames(pattern, opts);
    encode_stereo_wav(opts.sample_rate.as_hz(), &frames)
}

fn append_silence(out: &mut Vec<(i16, i16)>, sr: u32, secs: f32) {
    let n = ((sr as f32) * secs).round() as usize;
    out.resize(out.len() + n, (0, 0));
}

#[allow(clippy::too_many_arguments)]
fn append_sine(
    out: &mut Vec<(i16, i16)>,
    sr: u32,
    freq_hz: f32,
    secs: f32,
    amplitude: f32,
    left: bool,
    right: bool,
    soft_envelope: bool,
) {
    let count = ((sr as f32) * secs).round() as usize;
    let ramp = if soft_envelope {
        ((sr as usize) / 100).min(count / 4).max(1)
    } else {
        0
    };
    let amp = amplitude.clamp(0.0, 0.95) * f32::from(i16::MAX);

    for i in 0..count {
        let env = if ramp == 0 {
            1.0
        } else if i < ramp {
            (i as f32) / (ramp as f32)
        } else if count.saturating_sub(1 + i) < ramp {
            (count.saturating_sub(1 + i) as f32) / (ramp as f32)
        } else {
            1.0
        };
        let phase = TAU * freq_hz * (i as f32) / (sr as f32);
        let s = (phase.sin() * amp * env).round() as i16;
        out.push((if left { s } else { 0 }, if right { s } else { 0 }));
    }
}

fn append_dual_tone(
    out: &mut Vec<(i16, i16)>,
    sr: u32,
    freq_a: f32,
    freq_b: f32,
    secs: f32,
    per_tone_amp: f32,
) {
    let count = ((sr as f32) * secs).round() as usize;
    let ramp = ((sr as usize) / 50).min(count / 4).max(1);
    let amp = per_tone_amp.clamp(0.0, 0.475) * f32::from(i16::MAX);
    for i in 0..count {
        let env = if i < ramp {
            (i as f32) / (ramp as f32)
        } else if count.saturating_sub(1 + i) < ramp {
            (count.saturating_sub(1 + i) as f32) / (ramp as f32)
        } else {
            1.0
        };
        let t = (i as f32) / (sr as f32);
        let sum = (TAU * freq_a * t).sin() + (TAU * freq_b * t).sin();
        let s = (sum * amp * env).round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        out.push((s, s));
    }
}

fn append_hard_pulse(out: &mut Vec<(i16, i16)>, sr: u32, secs: f32, amplitude: f32) {
    let count = ((sr as f32) * secs).round() as usize;
    let val = (amplitude.clamp(0.0, 0.95) * f32::from(i16::MAX)).round() as i16;
    out.resize(out.len() + count, (val, val));
}

/// Non-blocking `aplay` child runner with immediate `[B]` cancellation support.
#[derive(Debug)]
pub struct PlaybackRunner {
    temp_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    playing: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    last_error: Arc<Mutex<Option<String>>>,
    join: Option<JoinHandle<()>>,
}

impl PlaybackRunner {
    pub fn new(temp_dir: PathBuf) -> Self {
        Self {
            temp_dir,
            cancel: Arc::new(AtomicBool::new(false)),
            playing: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
            last_error: Arc::new(Mutex::new(None)),
            join: None,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    pub fn take_last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|mut g| g.take())
    }

    /// Cancels any active `aplay` playback and waits briefly for cleanup.
    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.child.lock() {
            if let Some(ref mut child) = *guard {
                let _ = child.kill();
            }
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        self.playing.store(false, Ordering::Relaxed);
    }

    /// Plays `pattern` asynchronously via `aplay -q -D <device>`, stopping any prior tone first.
    pub fn play_pattern(
        &mut self,
        pattern: TestPattern,
        device: AlsaDevice,
        synth: SynthOptions,
        card: u32,
        pop_cfg: Option<PopReproConfig>,
    ) {
        self.cancel();
        self.cancel.store(false, Ordering::Relaxed);
        self.playing.store(true, Ordering::Relaxed);
        if let Ok(mut e) = self.last_error.lock() {
            *e = None;
        }

        let wav = generate_wav(pattern, synth);
        let cancel = Arc::clone(&self.cancel);
        let playing = Arc::clone(&self.playing);
        let child_slot = Arc::clone(&self.child);
        let last_err = Arc::clone(&self.last_error);
        let temp_dir = self.temp_dir.clone();

        let handle = thread::Builder::new()
            .name("diag-aplay".into())
            .spawn(move || {
                let res = if pattern == TestPattern::Max2PopRepro {
                    let cfg = pop_cfg.unwrap_or(PopReproConfig {
                        alsa_device: device,
                        synth,
                        ..PopReproConfig::default()
                    });
                    run_pop_repro_cycles(&wav, &temp_dir, card, cfg, &cancel, &child_slot)
                } else {
                    play_wav_once(&wav, &temp_dir, device, card, &cancel, &child_slot)
                };
                if let Err(err) = res {
                    if !cancel.load(Ordering::Relaxed) {
                        if let Ok(mut slot) = last_err.lock() {
                            *slot = Some(err.to_string());
                        }
                    }
                }
                playing.store(false, Ordering::Relaxed);
            })
            .ok();
        self.join = handle;
    }
}

impl Drop for PlaybackRunner {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn write_temp_wav(preferred_dir: &Path, wav: &[u8]) -> io::Result<PathBuf> {
    let dir = if fs::create_dir_all(preferred_dir).is_ok() {
        preferred_dir.to_path_buf()
    } else {
        let fallback = std::env::temp_dir().join("gizlet-diag");
        fs::create_dir_all(&fallback)?;
        fallback
    };
    let path = dir.join(format!("tone-{}.wav", std::process::id()));
    fs::write(&path, wav)?;
    Ok(path)
}

fn play_wav_once(
    wav: &[u8],
    temp_dir: &Path,
    device: AlsaDevice,
    card: u32,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let wav_path = write_temp_wav(temp_dir, wav)?;
    let dev_arg = device.as_aplay_arg_for_card(card);
    let mut cmd = Command::new("aplay");
    cmd.args(["-q", "-D", &dev_arg])
        .arg(&wav_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let child = crate::process::isolate_scoped_child(&mut cmd).spawn();

    let mut child = match child {
        Ok(c) => c,
        Err(err) => {
            let _ = fs::remove_file(&wav_path);
            return Err(err);
        }
    };

    if let Ok(mut guard) = child_slot.lock() {
        *guard = Some(child);
    } else {
        crate::process::kill_process_group(child.id());
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_file(&wav_path);
        return Ok(());
    }

    let result = loop {
        if cancel.load(Ordering::Relaxed) {
            if let Ok(mut guard) = child_slot.lock() {
                if let Some(mut c) = guard.take() {
                    crate::process::kill_process_group(c.id());
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
            break Ok(());
        }
        let exited = {
            let Ok(mut guard) = child_slot.lock() else {
                break Ok(());
            };
            match guard.as_mut() {
                Some(c) => match c.try_wait() {
                    Ok(Some(status)) => {
                        let done = guard.take().unwrap();
                        Some((status, done))
                    }
                    Ok(None) => None,
                    Err(err) => {
                        let _ = guard.take();
                        break Err(err);
                    }
                },
                None => break Ok(()),
            }
        };

        if let Some((status, done)) = exited {
            if status.success() || cancel.load(Ordering::Relaxed) {
                break Ok(());
            }
            let out = done.wait_with_output()?;
            let err_txt = String::from_utf8_lossy(&out.stderr);
            break Err(io::Error::other(format!(
                "aplay {} failed: {}",
                device.as_aplay_arg(),
                err_txt.trim()
            )));
        }
        thread::sleep(Duration::from_millis(20));
    };

    let _ = fs::remove_file(&wav_path);
    result
}

fn run_pop_repro_cycles(
    wav: &[u8],
    temp_dir: &Path,
    card: u32,
    cfg: PopReproConfig,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
) -> io::Result<()> {
    for idx in 0..cfg.cycles.max(1) {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if cfg.toggle_internal_speakers {
            let _ = set_internal_speakers(card, true);
        }
        play_wav_once(wav, temp_dir, cfg.alsa_device, card, cancel, child_slot)?;
        if cancel.load(Ordering::Relaxed) || idx + 1 >= cfg.cycles.max(1) {
            break;
        }
        if cfg.toggle_internal_speakers {
            let _ = set_internal_speakers(card, false);
        }
        let mut waited = 0_u64;
        while waited < cfg.inter_cycle_gap_ms {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let step = (cfg.inter_cycle_gap_ms - waited).min(25);
            thread::sleep(Duration::from_millis(step));
            waited += step;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Complete Inspection Snapshot + Full Session Restore
// ---------------------------------------------------------------------------

/// Baseline captured by [`AudioDiagSession`] prior to making diagnostic changes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AudioBaseline {
    pub card: u32,
    pub playback_mux: Option<PlaybackMux>,
    pub internal_speakers: Option<bool>,
    pub speaker: Option<bool>,
    pub master_volume: Option<i64>,
    pub dac_volume: Option<i64>,
    pub line_out_volume: Option<i64>,
    pub headphone_volume: Option<i64>,
    pub boost_gain_db: Option<f32>,
    pub jack_inserted: Option<bool>,
    pub pmdown_time_ms: Option<i32>,
    pub jack_service_was_active: Option<bool>,
}

/// Complete live hardware audio inspection snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioHardwareReport {
    pub timestamp_utc: String,
    pub board: BoardModel,
    pub card: Option<AlsaCard>,
    pub mixer: MixerState,
    pub jack_inserted: Option<bool>,
    pub jack_transitions: u64,
    pub jack_service_active: Option<bool>,
    pub gpio_hp_det: Option<DebugGpioPin>,
    pub gpio_ext_amp: Option<DebugGpioPin>,
    pub clk_i2s1_out: Option<ClockSummaryEntry>,
    pub audio_clock: Option<ClockSummaryEntry>,
    pub pcm_status: PcmSubstreamInfo,
    pub pmdown_time_ms: Option<i32>,
    pub rk817: Option<Rk817Regmap>,
    pub boost_gain_db: Option<f32>,
    pub boost_max_db: Option<f32>,
    pub pipewire_sink: Option<String>,
    pub pipewire_suspended: bool,
}

impl AudioHardwareReport {
    /// Formats a detailed multi-line diagnostic section for logs / `/data/device/diagnostics/`.
    pub fn format_snapshot_entry(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "=== Audio Diagnostic Snapshot ({}) ===",
            self.timestamp_utc
        );
        let _ = writeln!(out, "Board: {}", self.board.short_name());
        if let Some(card) = &self.card {
            let _ = writeln!(
                out,
                "Card: {} [{}] {} - {}",
                card.index, card.id, card.driver, card.name
            );
        } else {
            let _ = writeln!(out, "Card: none detected");
        }
        let _ = writeln!(
            out,
            "Playback Mux: {} | Internal Speakers: {} | Master: {}",
            self.mixer
                .playback_mux
                .as_ref()
                .map(|m| m.as_amixer_arg())
                .unwrap_or("n/a"),
            match self.mixer.internal_speakers {
                Some(true) => "on",
                Some(false) => "off",
                None => "n/a",
            },
            self.mixer
                .master
                .as_ref()
                .map(|m| format!(
                    "{}/{} ({})",
                    m.value,
                    m.max,
                    m.db.map(|d| format!("{d:.2}dB"))
                        .unwrap_or_else(|| "n/a".into())
                ))
                .unwrap_or_else(|| "n/a".into())
        );
        let fmt_vol = |v: Option<&MixerVolume>| {
            v.map(|m| {
                format!(
                    "{}/{} ({})",
                    m.value,
                    m.max,
                    m.db.map(|d| format!("{d:.2}dB"))
                        .unwrap_or_else(|| "n/a".into())
                )
            })
            .unwrap_or_else(|| "n/a".into())
        };
        if self.mixer.dac.is_some() || self.mixer.line_out.is_some() || self.mixer.speaker.is_some() {
            let _ = writeln!(
                out,
                "DAC: {} | Line Out: {} | Headphone: {} | Speaker: {}",
                fmt_vol(self.mixer.dac.as_ref()),
                fmt_vol(self.mixer.line_out.as_ref()),
                fmt_vol(self.mixer.headphone.as_ref()),
                match self.mixer.speaker {
                    Some(true) => "on",
                    Some(false) => "off",
                    None => "n/a",
                },
            );
        }
        if self.boost_gain_db.is_some() || self.pipewire_sink.is_some() {
            let _ = writeln!(
                out,
                "Gizlet Boost: {} | PipeWire: {} (suspended: {})",
                self.boost_gain_db
                    .map(|d| format!("{d:+.1} dB"))
                    .unwrap_or_else(|| "n/a".into()),
                self.pipewire_sink.as_deref().unwrap_or("n/a"),
                self.pipewire_suspended,
            );
        }
        if !self.mixer.controls.is_empty() && self.rk817.is_none() {
            let _ = writeln!(out, "Simple Mixer Controls ({}):", self.mixer.controls.len());
            for c in &self.mixer.controls {
                let mut parts = Vec::new();
                if let Some(v) = &c.volume {
                    let db = v.db.map(|d| format!(" ({d:.1}dB)")).unwrap_or_default();
                    parts.push(format!("{}/{}{db}", v.value, v.max));
                }
                if let Some(sw) = c.switch_on {
                    parts.push(if sw { "[on]" } else { "[off]" }.into());
                }
                if let Some(it) = &c.item0 {
                    parts.push(format!("'{it}'"));
                }
                let _ = writeln!(out, "  {}: {}", c.name, parts.join(" "));
            }
        }
        let _ = writeln!(
            out,
            "SW_HEADPHONE_INSERT: {} (transitions: {}) | gizlet-audio-jack: {}",
            match self.jack_inserted {
                Some(true) => "INSERTED",
                Some(false) => "removed",
                None => "n/a",
            },
            self.jack_transitions,
            match self.jack_service_active {
                Some(true) => "active",
                Some(false) => "inactive/paused",
                None => "n/a",
            }
        );
        let _ = writeln!(
            out,
            "pmdown_time: {}",
            self.pmdown_time_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "n/a".into())
        );
        if let Some(hp) = &self.gpio_hp_det {
            let _ = writeln!(out, "GPIO2_PC6 (HP detect): {}", hp.raw_line);
        } else {
            let _ = writeln!(out, "GPIO2_PC6 (HP detect): unavailable");
        }
        if let Some(amp) = &self.gpio_ext_amp {
            let _ = writeln!(out, "GPIO3_PA7 (Ext amp): {}", amp.raw_line);
        } else {
            let _ = writeln!(out, "GPIO3_PA7 (Ext amp): unavailable");
        }
        if let Some(clk) = &self.clk_i2s1_out {
            let _ = writeln!(
                out,
                "clk_i2s1_out: rate={} Hz, enable_cnt={}, prepare_cnt={}",
                clk.rate_hz, clk.enable_cnt, clk.prepare_cnt
            );
        } else {
            let _ = writeln!(out, "clk_i2s1_out: unavailable");
        }
        let _ = writeln!(
            out,
            "PCM sub0: state={}, rate={} Hz, fmt={}, ch={}",
            self.pcm_status.state,
            self.pcm_status
                .rate_hz
                .map(|r| r.to_string())
                .unwrap_or_else(|| "n/a".into()),
            self.pcm_status.format.as_deref().unwrap_or("n/a"),
            self.pcm_status
                .channels
                .map(|c| c.to_string())
                .unwrap_or_else(|| "n/a".into())
        );
        if let Some(regmap) = &self.rk817 {
            let s = regmap.summarize();
            let fmt_opt = |v: Option<u8>| {
                v.map(|b| format!("0x{b:02x}"))
                    .unwrap_or_else(|| "n/a".into())
            };
            let _ = writeln!(
                out,
                "RK817 Summary: DTOP_0x15={} APLL_0x47={} DDAC_0x30={} MUTE_0x38={} HP_0x3d={} SPK_0x40={} VOL={}/{}dB",
                fmt_opt(s.dtop_digen_0x15),
                fmt_opt(s.apll_cfg5_0x47),
                fmt_opt(s.ddac_popd_0x30),
                fmt_opt(s.ddac_mute_0x38),
                fmt_opt(s.ahp_cfg0_0x3d),
                fmt_opt(s.aclassd_cfg1_0x40),
                s.dac_voll_db
                    .map(|d| format!("{d:.1}"))
                    .unwrap_or_else(|| "n/a".into()),
                s.dac_volr_db
                    .map(|d| format!("{d:.1}"))
                    .unwrap_or_else(|| "n/a".into()),
            );
            let _ = writeln!(out, "RK817 Registers (0x12..0x4f):");
            out.push_str(&regmap.format_range_0x12_0x4f());
        } else {
            let _ = writeln!(out, "RK817 Regmap: unavailable");
        }
        let _ = writeln!(out);
        out
    }
}

/// Interactive audio diagnostic session that captures initial hardware state
/// and restores 100% of modified controls on [`AudioDiagSession::restore`] or `Drop`.
#[derive(Debug)]
pub struct AudioDiagSession {
    paths: AudioPaths,
    baseline: AudioBaseline,
    // Only boards without a declared Line Out default need a boot-scoped reset value.
    line_out_reset_path: Option<PathBuf>,
    pmdown_baselines: Vec<(PathBuf, i32)>,
    mux_modified: bool,
    speakers_modified: bool,
    speaker_modified: bool,
    master_modified: bool,
    dac_modified: bool,
    line_out_modified: bool,
    headphone_modified: bool,
    boost_modified: bool,
    current_boost_db: f32,
    pmdown_modified: bool,
    jack_service_paused: bool,
    gpio3_pa7_override: Option<GpioLineHandle>,
    jack_listener: Option<JackListener>,
    playback: PlaybackRunner,
    #[cfg(target_os = "linux")]
    pw_suspend: Option<crate::pipewire::linux::OnboardDeviceSuspendGuard>,
}

fn capture_pmdown_baselines(paths: &AudioPaths, card: u32) -> Vec<(PathBuf, i32)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut candidates = discover_pmdown_time_paths(paths, card);
    if paths.pmdown_time.is_file() {
        candidates.push(paths.pmdown_time.clone());
    }
    for path in candidates {
        let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(key) {
            continue;
        }
        if let Some(ms) = read_optional_trimmed(&path).and_then(|s| s.parse::<i32>().ok()) {
            out.push((path, ms));
        }
    }
    out
}

/// Decides whether restoring `Line Out` after diagnostic edits should reconcile
/// against live headphone jack state (`Some(true)` -> full-scale headphones,
/// `Some(false)` -> saved speaker trim after unplugging headphones) or fall back
/// to the entry-time baseline (`None`).
pub(crate) fn line_out_restore_mode(
    baseline_jack: Option<bool>,
    live_jack: Option<bool>,
) -> Option<bool> {
    match (baseline_jack, live_jack) {
        (_, Some(true)) => Some(true),
        (Some(true), Some(false)) => Some(false),
        _ => None,
    }
}

fn probe_live_jack_state(paths: &AudioPaths, listener: Option<&JackListener>) -> Option<bool> {
    if let Some(plugged) = discover_jack_nodes(paths)
        .iter()
        .find_map(|c| query_jack_switch_state(&c.dev_node).ok())
    {
        return Some(plugged);
    }
    listener.filter(|l| l.is_active()).map(|l| l.is_inserted())
}

struct RestoreOps<'a> {
    write_sysfs: &'a mut dyn FnMut(&Path, &str) -> io::Result<()>,
    set_mux: &'a mut dyn FnMut(u32, &PlaybackMux) -> io::Result<()>,
    set_speakers: &'a mut dyn FnMut(u32, bool) -> io::Result<()>,
    set_master: &'a mut dyn FnMut(u32, u8) -> io::Result<()>,
    set_jack_running: &'a mut dyn FnMut(bool) -> io::Result<()>,
    is_jack_active: &'a mut dyn FnMut() -> Option<bool>,
    query_jack_inserted: &'a mut dyn FnMut(&AudioPaths) -> Option<bool>,
}

impl AudioDiagSession {
    /// Starts an interactive audio diagnostic session for `card` (usually `0`),
    /// recording initial mixer controls, `pmdown_time`, and `gizlet-audio-jack` state.
    pub fn open(paths: AudioPaths, card: u32) -> Self {
        let is_real_asound = paths.asound_dir == Path::new("/proc/asound");
        let initial_boost_db = if is_real_asound {
            crate::pipewire::query_graph()
                .ok()
                .and_then(|g| g.onboard_boost_sink()?.boost_gain_db)
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        let pw_suspend = is_real_asound
            .then(|| crate::pipewire::linux::OnboardDeviceSuspendGuard::suspend_card(card))
            .flatten();
        let mixer = read_mixer(card).unwrap_or_default();
        let entry_jack = probe_live_jack_state(&paths, None);
        let baseline = AudioBaseline {
            card,
            playback_mux: mixer.playback_mux,
            internal_speakers: mixer.internal_speakers,
            speaker: mixer.speaker,
            master_volume: mixer.master.map(|m| m.value),
            dac_volume: mixer.dac.map(|m| m.value),
            line_out_volume: mixer.line_out.map(|m| m.value),
            headphone_volume: mixer.headphone.map(|m| m.value),
            boost_gain_db: initial_boost_db,
            jack_inserted: entry_jack,
            pmdown_time_ms: read_pmdown_time_for_card(&paths, card),
            jack_service_was_active: is_jack_service_active(),
        };
        let line_out_reset_path = (cfg!(target_os = "linux")
            && is_real_asound
            && crate::audio_tuning::BoardAudioConfig::current()
                .and_then(|board| board.line_out_default)
                .is_none())
        .then(|| PathBuf::from(crate::audio_tuning::LINE_OUT_BASELINE_PATH));
        let pmdown_baselines = capture_pmdown_baselines(&paths, card);
        let temp_dir = paths.wav_temp_dir.clone();
        Self {
            paths,
            baseline,
            line_out_reset_path,
            pmdown_baselines,
            mux_modified: false,
            speakers_modified: false,
            speaker_modified: false,
            master_modified: false,
            dac_modified: false,
            line_out_modified: false,
            headphone_modified: false,
            boost_modified: false,
            current_boost_db: initial_boost_db.unwrap_or(0.0),
            pmdown_modified: false,
            jack_service_paused: false,
            gpio3_pa7_override: None,
            jack_listener: None,
            playback: PlaybackRunner::new(temp_dir),
            #[cfg(target_os = "linux")]
            pw_suspend,
        }
    }

    pub fn baseline(&self) -> &AudioBaseline {
        &self.baseline
    }

    pub fn paths(&self) -> &AudioPaths {
        &self.paths
    }

    /// Starts background `SW_HEADPHONE_INSERT` jack event listening if not already active.
    pub fn ensure_jack_listener(&mut self) -> io::Result<()> {
        if self.jack_listener.as_ref().is_some_and(|l| l.is_active()) {
            return Ok(());
        }
        let listener = JackListener::start(&self.paths)?;
        if self.baseline.jack_inserted.is_none() {
            self.baseline.jack_inserted = probe_live_jack_state(&self.paths, Some(&listener));
        }
        self.jack_listener = Some(listener);
        Ok(())
    }

    /// Pauses `gizlet-audio-jack.service` only if it was initially active.
    pub fn pause_jack_service(&mut self) -> io::Result<()> {
        if self.baseline.jack_service_was_active != Some(true) || self.jack_service_paused {
            return Ok(());
        }
        set_jack_service_running(false)?;
        self.jack_service_paused = true;
        Ok(())
    }

    /// Resumes `gizlet-audio-jack.service` if paused by this session.
    pub fn resume_jack_service(&mut self) -> io::Result<()> {
        if !self.jack_service_paused {
            return Ok(());
        }
        set_jack_service_running(true)?;
        self.jack_service_paused = false;
        Ok(())
    }

    pub fn is_jack_service_paused(&self) -> bool {
        self.jack_service_paused
    }

    pub fn set_playback_mux(&mut self, mux: &PlaybackMux) -> io::Result<()> {
        set_playback_mux(self.baseline.card, mux)?;
        self.mux_modified = true;
        Ok(())
    }

    pub fn set_internal_speakers(&mut self, on: bool) -> io::Result<()> {
        set_internal_speakers(self.baseline.card, on)?;
        self.speakers_modified = true;
        Ok(())
    }

    pub fn set_master_volume(&mut self, level: u8) -> io::Result<()> {
        set_master_volume(self.baseline.card, level)?;
        self.master_modified = true;
        Ok(())
    }

    pub fn set_dac_volume(&mut self, level: i64) -> io::Result<()> {
        set_mixer_volume(self.baseline.card, "DAC", level)?;
        self.dac_modified = true;
        Ok(())
    }

    pub fn set_line_out_volume(&mut self, level: i64) -> io::Result<()> {
        set_mixer_volume(self.baseline.card, "Line Out", level)?;
        self.line_out_modified = true;
        Ok(())
    }

    pub fn set_headphone_volume(&mut self, level: i64) -> io::Result<()> {
        set_mixer_volume(self.baseline.card, "Headphone", level)?;
        self.headphone_modified = true;
        Ok(())
    }

    pub fn set_speaker_switch(&mut self, on: bool) -> io::Result<()> {
        set_mixer_switch(self.baseline.card, "Speaker", on)?;
        self.speaker_modified = true;
        Ok(())
    }

    pub fn set_boost_gain_db(&mut self, gain_db: f32) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            if self.paths.asound_dir == Path::new("/proc/asound") {
                let mut mgr = crate::pipewire::linux::PwManager::connect("gizlet-diag-boost")
                    .map_err(io::Error::other)?;
                mgr.set_onboard_boost_gain_db(gain_db)
                    .map_err(io::Error::other)?;
            }
        }
        self.current_boost_db = gain_db;
        self.boost_modified = true;
        Ok(())
    }

    /// Suspends or resumes PipeWire's onboard ALSA card profile so direct
    /// `hw`/`plughw` playback avoids `EBUSY` while `default` playback routes
    /// through the live PipeWire + `gizlet_boost` filter-chain graph.
    pub fn set_pipewire_suspended(&mut self, suspend: bool) {
        #[cfg(target_os = "linux")]
        {
            if self.paths.asound_dir != Path::new("/proc/asound") {
                return;
            }
            if suspend {
                if self.pw_suspend.is_none() {
                    self.pw_suspend =
                        crate::pipewire::linux::OnboardDeviceSuspendGuard::suspend_card(
                            self.baseline.card,
                        );
                }
            } else if self.pw_suspend.take().is_some() {
                for _ in 0..15 {
                    if crate::pipewire::query_graph()
                        .ok()
                        .is_some_and(|g| g.onboard_hw_sink().is_some())
                    {
                        break;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
                if self.boost_modified {
                    if let Ok(mut mgr) =
                        crate::pipewire::linux::PwManager::connect("gizlet-diag-boost")
                    {
                        let _ = mgr.set_onboard_boost_gain_db(self.current_boost_db);
                    }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = suspend;
        }
    }

    pub fn is_pipewire_suspended(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.pw_suspend.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    fn preserve_line_out_for_reset(&self) {
        if let (Some(path), Some(level)) = (
            self.line_out_reset_path.as_deref(),
            self.baseline
                .line_out_volume
                .and_then(|v| u8::try_from(v).ok()),
        ) {
            crate::audio_tuning::capture_line_out_baseline(path, level);
        }
    }

    /// Applies any snapped/clamped saved tuning values to hardware and promotes
    /// them into the session baseline so subsequent reset (`Y`) or exit (`B`)
    /// retains the committed values.
    pub fn commit_tuning_baseline(
        &mut self,
        line_out: Option<i64>,
        boost_db: Option<f32>,
    ) -> io::Result<()> {
        if let Some(lo) = line_out {
            // START changes what Y restores in diagnostics. Settings must still
            // restore the level from before the first saved override.
            self.preserve_line_out_for_reset();
            if self.line_out_modified && self.paths.asound_dir == Path::new("/proc/asound") {
                set_mixer_volume(self.baseline.card, "Line Out", lo)?;
            }
            self.baseline.line_out_volume = Some(lo);
            self.line_out_modified = false;
        }
        if let Some(b) = boost_db {
            if (self.current_boost_db - b).abs() > 0.05 {
                self.set_boost_gain_db(b)?;
            }
            self.baseline.boost_gain_db = Some(b);
            self.current_boost_db = b;
            self.boost_modified = false;
        }
        Ok(())
    }

    pub fn set_pmdown_time(&mut self, ms: i32) -> io::Result<()> {
        if !self.pmdown_modified {
            if self.pmdown_baselines.is_empty() {
                self.pmdown_baselines = capture_pmdown_baselines(&self.paths, self.baseline.card);
            }
            if self.baseline.pmdown_time_ms.is_none() {
                self.baseline.pmdown_time_ms =
                    read_pmdown_time_for_card(&self.paths, self.baseline.card);
            }
        }
        write_pmdown_time_for_card(&self.paths, self.baseline.card, ms)?;
        self.pmdown_modified = true;
        Ok(())
    }

    /// Drives `GPIO3_PA7` directly via Linux GPIO cdev v2 ioctls (`gpiochip3`, line `7`).
    ///
    /// Returns `EBUSY` if the kernel sound driver holds the pin (such as R36MAX2
    /// `'Internal Speakers'`); the line handle is closed on [`Self::restore`] or `Drop`.
    pub fn set_gpio3_pa7_override(&mut self, high: bool) -> io::Result<()> {
        if let Some(handle) = self.gpio3_pa7_override.as_mut() {
            handle.set_value(high)
        } else {
            let handle = GpioLineHandle::request_output(
                EXT_AMP_GPIO.0,
                EXT_AMP_GPIO.1,
                high,
                "gizlet-audio-diag",
            )?;
            self.gpio3_pa7_override = Some(handle);
            Ok(())
        }
    }

    /// Releases the `GPIO3_PA7` cdev fd so the kernel/audio driver regains normal control.
    pub fn release_gpio3_pa7_override(&mut self) {
        self.gpio3_pa7_override = None;
    }

    pub fn has_gpio3_pa7_override(&self) -> bool {
        self.gpio3_pa7_override.is_some()
    }

    pub fn playback(&mut self) -> &mut PlaybackRunner {
        &mut self.playback
    }

    /// Collects a full hardware snapshot from sysfs, debugfs, ALSA procfs, and `amixer`.
    pub fn inspect_hardware(&self) -> AudioHardwareReport {
        let mut rep = inspect_hardware_with(
            &self.paths,
            self.baseline.card,
            self.jack_listener.as_ref(),
            read_mixer(self.baseline.card).ok(),
            if self.jack_service_paused {
                Some(false)
            } else {
                is_jack_service_active()
            },
        );
        rep.pipewire_suspended = self.is_pipewire_suspended();
        if self.paths.asound_dir == Path::new("/proc/asound") {
            if let Ok(graph) = crate::pipewire::query_graph() {
                rep.pipewire_sink = graph.default_sink().map(crate::pipewire::SinkInfo::display_label);
                if let Some(sink) = graph.onboard_boost_sink() {
                    rep.boost_gain_db = Some(if self.boost_modified {
                        self.current_boost_db
                    } else {
                        sink.boost_gain_db.unwrap_or(0.0)
                    });
                    rep.boost_max_db = Some(crate::pipewire::probe_boost_max_db());
                }
            }
        }
        rep
    }

    /// Appends a complete timestamped snapshot to `paths.snapshot_log`.
    pub fn save_snapshot(&self) -> io::Result<PathBuf> {
        let report = self.inspect_hardware();
        write_snapshot_report(&self.paths.snapshot_log, &report)?;
        Ok(self.paths.snapshot_log.clone())
    }

    /// Restores every setting modified by this session in safe order:
    /// 1. Cancel active `aplay` child.
    /// 2. Release `GPIO3_PA7` cdev handle before touching ALSA controls.
    /// 3. Restore `pmdown_time` (per-link sysfs targets and module fallback).
    /// 4. Restore `Master` volume.
    /// 5. Resume `gizlet-audio-jack.service` if this session paused it.
    /// 6. Reconcile `Playback Mux` / `Internal Speakers` with live `SW_HEADPHONE_INSERT`
    ///    when `gizlet-audio-jack.service` is active and jack state is readable;
    ///    otherwise restore entry-time mixer routing.
    pub fn restore(&mut self) -> io::Result<()> {
        let listener = self.jack_listener.take();
        let mut write_fn = write_sysfs;
        let mut mux_fn = set_playback_mux;
        let mut spk_fn = set_internal_speakers;
        let mut master_fn = set_master_volume;
        let mut jack_ctl_fn = set_jack_service_running;
        let mut jack_active_fn = is_jack_service_active;
        let mut jack_probe_fn =
            |paths: &AudioPaths| probe_live_jack_state(paths, listener.as_ref());
        let mut ops = RestoreOps {
            write_sysfs: &mut write_fn,
            set_mux: &mut mux_fn,
            set_speakers: &mut spk_fn,
            set_master: &mut master_fn,
            set_jack_running: &mut jack_ctl_fn,
            is_jack_active: &mut jack_active_fn,
            query_jack_inserted: &mut jack_probe_fn,
        };
        let mut res = self.restore_with(&mut ops);
        self.jack_listener = listener;
        let card = self.baseline.card;
        let mut record = |r: io::Result<()>| {
            if let Err(e) = r {
                if res.is_ok() {
                    res = Err(e);
                }
            }
        };
        if self.dac_modified {
            if let Some(v) = self.baseline.dac_volume {
                record(set_mixer_volume(card, "DAC", v));
            }
            self.dac_modified = false;
        }
        if self.line_out_modified {
            let live_jack = probe_live_jack_state(&self.paths, self.jack_listener.as_ref());
            let reconcile_hp = line_out_restore_mode(self.baseline.jack_inserted, live_jack);
            #[cfg(target_os = "linux")]
            let reconciled = if self.paths.asound_dir == Path::new("/proc/asound") {
                if let Some(headphones) = reconcile_hp {
                    let saved = crate::audio_tuning::AudioTuning::load(&crate::apps::prefix());
                    let board = crate::audio_tuning::BoardAudioConfig::current();
                    if saved.line_out_level.is_some() {
                        self.preserve_line_out_for_reset();
                    }
                    if saved.line_out_level.is_some()
                        || board.as_ref().and_then(|b| b.line_out_default).is_some()
                        || crate::audio_tuning::read_default_line_out_baseline().is_some()
                    {
                        record(
                            crate::audio_tuning::apply_onboard_line_out(
                                card,
                                saved,
                                headphones,
                                board.as_ref(),
                            )
                            .map(|_| ())
                            .map_err(io::Error::other),
                        );
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            #[cfg(not(target_os = "linux"))]
            let reconciled = {
                let _ = reconcile_hp;
                false
            };
            if !reconciled {
                if let Some(v) = self.baseline.line_out_volume {
                    record(set_mixer_volume(card, "Line Out", v));
                }
            }
            self.line_out_modified = false;
        }
        if self.headphone_modified {
            if let Some(v) = self.baseline.headphone_volume {
                record(set_mixer_volume(card, "Headphone", v));
            }
            self.headphone_modified = false;
        }
        if self.speaker_modified {
            if let Some(on) = self.baseline.speaker {
                record(set_mixer_switch(card, "Speaker", on));
            }
            self.speaker_modified = false;
        }
        if self.boost_modified {
            let target = self.baseline.boost_gain_db.unwrap_or(0.0);
            #[cfg(target_os = "linux")]
            if self.paths.asound_dir == Path::new("/proc/asound") {
                if let Ok(mut mgr) =
                    crate::pipewire::linux::PwManager::connect("gizlet-diag-restore")
                {
                    record(mgr.set_onboard_boost_gain_db(target).map_err(io::Error::other));
                }
            }
            self.current_boost_db = target;
            self.boost_modified = false;
        }
        // Keep `pw_suspend` intact across in-session `Y` resets so direct `hw`/`plughw`
        // playback continues to own the card; `Drop` releases it when leaving the page.
        res
    }

    fn restore_with(&mut self, ops: &mut RestoreOps<'_>) -> io::Result<()> {
        let mut first_err = None;
        let mut record_err = |res: io::Result<()>| {
            if let Err(err) = res {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        };

        self.playback.cancel();
        self.gpio3_pa7_override = None;

        if self.pmdown_modified {
            if !self.pmdown_baselines.is_empty() {
                for (path, orig_ms) in &self.pmdown_baselines {
                    record_err((ops.write_sysfs)(path, &orig_ms.to_string()));
                }
            } else if let Some(ms) = self.baseline.pmdown_time_ms {
                record_err((ops.write_sysfs)(&self.paths.pmdown_time, &ms.to_string()));
            }
            self.pmdown_modified = false;
        }
        if self.master_modified {
            if let Some(vol) = self.baseline.master_volume {
                record_err((ops.set_master)(
                    self.baseline.card,
                    vol.clamp(0, 255) as u8,
                ));
            }
            self.master_modified = false;
        }

        let resumed_jack = if self.jack_service_paused {
            let res = (ops.set_jack_running)(true);
            let ok = res.is_ok();
            record_err(res);
            if ok {
                self.jack_service_paused = false;
            }
            ok
        } else {
            false
        };

        if self.mux_modified || self.speakers_modified || resumed_jack {
            let jack_active = if resumed_jack {
                (ops.is_jack_active)().unwrap_or(true)
            } else {
                (ops.is_jack_active)()
                    .unwrap_or(self.baseline.jack_service_was_active == Some(true))
            };
            let live_jack = jack_active
                .then(|| (ops.query_jack_inserted)(&self.paths))
                .flatten();

            if let Some(plugged) = live_jack {
                let board = detect_board_model_from(&self.paths.compatible, &self.paths.model);
                let has_internal_speakers =
                    self.baseline.internal_speakers.is_some() || board.uses_external_speaker_amp();
                if has_internal_speakers {
                    if self.mux_modified {
                        if let Some(mux) = &self.baseline.playback_mux {
                            record_err((ops.set_mux)(self.baseline.card, mux));
                        }
                    }
                    record_err((ops.set_speakers)(self.baseline.card, !plugged));
                } else {
                    let target_mux = if plugged {
                        PlaybackMux::Hp
                    } else {
                        PlaybackMux::Spk
                    };
                    record_err((ops.set_mux)(self.baseline.card, &target_mux));
                }
            } else {
                if self.mux_modified {
                    if let Some(mux) = &self.baseline.playback_mux {
                        record_err((ops.set_mux)(self.baseline.card, mux));
                    }
                }
                if self.speakers_modified {
                    if let Some(on) = self.baseline.internal_speakers {
                        record_err((ops.set_speakers)(self.baseline.card, on));
                    }
                }
            }

            self.mux_modified = false;
            self.speakers_modified = false;
        }

        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

impl Drop for AudioDiagSession {
    fn drop(&mut self) {
        let _ = self.restore();
        #[cfg(target_os = "linux")]
        {
            self.pw_suspend = None;
        }
    }
}

/// Inspects live/mock hardware state without requiring an active `AudioDiagSession`.
pub fn inspect_hardware_with(
    paths: &AudioPaths,
    card_index: u32,
    jack_listener: Option<&JackListener>,
    mixer_override: Option<MixerState>,
    jack_service_active: Option<bool>,
) -> AudioHardwareReport {
    let board = detect_board_model_from(&paths.compatible, &paths.model);
    let cards = list_cards(paths);
    let card = cards
        .iter()
        .find(|c| c.index == card_index)
        .or_else(|| cards.first())
        .cloned();
    let mixer = mixer_override.unwrap_or_default();

    let gpio_pins = read_optional_trimmed(&paths.debug_gpio)
        .map(|s| parse_debug_gpio(&s))
        .unwrap_or_default();
    let is_rk3326_r36 = !matches!(board, BoardModel::Other(_));
    let gpio_hp_det = is_rk3326_r36
        .then(|| find_gpio_pin(&gpio_pins, HP_DET_GPIO.0, HP_DET_GPIO.1))
        .flatten()
        .or_else(|| find_gpio_by_label(&gpio_pins, "headphone"))
        .cloned();
    let gpio_ext_amp = is_rk3326_r36
        .then(|| find_gpio_pin(&gpio_pins, EXT_AMP_GPIO.0, EXT_AMP_GPIO.1))
        .flatten()
        .or_else(|| find_gpio_by_label(&gpio_pins, "internal speakers"))
        .or_else(|| find_gpio_by_label(&gpio_pins, "speaker"))
        .or_else(|| find_gpio_by_label(&gpio_pins, "pa-en"))
        .cloned();

    let clk_summary_raw = read_optional_trimmed(&paths.clk_summary);
    let clk_i2s1_out = clk_summary_raw.as_deref().and_then(parse_clk_i2s1_out);
    let audio_clock = clk_summary_raw.as_deref().and_then(parse_audio_clock);

    let pcm_dir = paths
        .asound_dir
        .join(format!("card{card_index}/pcm0p/sub0"));
    let pcm_status_raw = read_optional_trimmed(&pcm_dir.join("status")).unwrap_or_default();
    let pcm_hw_raw = read_optional_trimmed(&pcm_dir.join("hw_params")).unwrap_or_default();
    let pcm_status = parse_pcm_status(&pcm_status_raw, &pcm_hw_raw);

    let (jack_inserted, jack_transitions) = if let Some(l) = jack_listener {
        (Some(l.is_inserted()), l.transitions())
    } else {
        let probed = discover_jack_nodes(paths)
            .iter()
            .find_map(|c| query_jack_switch_state(&c.dev_node).ok());
        (probed, 0)
    };

    AudioHardwareReport {
        timestamp_utc: format_utc_timestamp(SystemTime::now()),
        board,
        card,
        mixer,
        jack_inserted,
        jack_transitions,
        jack_service_active,
        gpio_hp_det,
        gpio_ext_amp,
        clk_i2s1_out,
        audio_clock,
        pcm_status,
        pmdown_time_ms: read_pmdown_time_for_card(paths, card_index),
        rk817: read_rk817_regmap(paths),
        boost_gain_db: None,
        boost_max_db: None,
        pipewire_sink: None,
        pipewire_suspended: false,
    }
}

/// Appends a formatted [`AudioHardwareReport`] entry to `log_path`, creating parent directories.
pub fn write_snapshot_report(log_path: &Path, report: &AudioHardwareReport) -> io::Result<()> {
    if let Some(parent) = log_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    file.write_all(report.format_snapshot_entry().as_bytes())?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockAudioTree {
        root: PathBuf,
    }

    impl MockAudioTree {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("gizlet-audio-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn write(&self, rel: &str, bytes: &[u8]) {
            let p = self.root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }

        fn paths(&self) -> AudioPaths {
            AudioPaths {
                asound_dir: self.root.join("asound"),
                sound_class_dir: self.root.join("sys/class/sound"),
                platform_devices_dir: self.root.join("sys/devices/platform"),
                debug_gpio: self.root.join("debug/gpio"),
                clk_summary: self.root.join("debug/clk/clk_summary"),
                regmap_dir: self.root.join("debug/regmap"),
                pmdown_time: self.root.join("snd_soc_core/pmdown_time"),
                compatible: self.root.join("dt/compatible"),
                model: self.root.join("dt/model"),
                sys_input: self.root.join("sys/class/input"),
                proc_bus_input: self.root.join("proc/bus/input/devices"),
                snapshot_log: self.root.join("data/audio-snapshots.log"),
                wav_temp_dir: self.root.join("tmp"),
            }
        }
    }

    impl Drop for MockAudioTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn parses_proc_asound_cards_and_amixer_scontents() {
        let cards = parse_proc_asound_cards(
            " 0 [R36MAX2        ]: simple-card - R36MAX2\n                      R36MAX2\n",
        );
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].index, 0);
        assert_eq!(cards[0].id, "R36MAX2");
        assert_eq!(cards[0].driver, "simple-card");
        assert_eq!(cards[0].name, "R36MAX2");

        let scontents = "\
Simple mixer control 'Master',0
  Capabilities: pvolume pvolume-joined
  Playback channels: Mono
  Limits: Playback 0 - 255
  Mono: Playback 195 [-22.50dB]
Simple mixer control 'Internal Speakers',0
  Capabilities: pswitch pswitch-joined
  Playback channels: Mono
  Mono: Playback [on]
Simple mixer control 'Playback Mux',0
  Capabilities: enum
  Items: 'HP' 'SPK'
  Item0: 'HP'
Simple mixer control 'DAC',0
  Capabilities: pvolume
  Playback channels: Front Left - Front Right
  Limits: Playback 0 - 255
  Front Left: Playback 255 [0.00dB]
  Front Right: Playback 255 [0.00dB]
";
        let mixer = parse_amixer_scontents(scontents);
        assert_eq!(mixer.playback_mux, Some(PlaybackMux::Hp));
        assert_eq!(mixer.playback_mux_items, vec!["HP", "SPK"]);
        assert_eq!(mixer.internal_speakers, Some(true));
        let master = mixer.master.as_ref().unwrap();
        assert_eq!(master.value, 195);
        assert_eq!(master.max, 255);
        assert_eq!(master.db, Some(-22.5));
        assert_eq!(mixer.dac.as_ref().unwrap().value, 255);

        // Max2 and V12 keep Playback Mux = HP always; Internal Speakers on means Speaker output.
        for amplified in [BoardModel::R36Max2, BoardModel::R36sV12] {
            assert_eq!(
                classify_local_output(None, &mixer, &amplified),
                Some(LocalAudioOutput::Speaker)
            );
            assert_eq!(
                classify_local_output(Some(true), &mixer, &amplified),
                Some(LocalAudioOutput::Headphones)
            );
        }
        // V30 without jack state uses Playback Mux; amplified boards without Internal Speakers do not guess from HP mux.
        let v30_mixer = MixerState {
            internal_speakers: None,
            ..mixer.clone()
        };
        assert_eq!(
            classify_local_output(None, &v30_mixer, &BoardModel::R36sV30),
            Some(LocalAudioOutput::Headphones)
        );
        assert_eq!(
            classify_local_output(None, &v30_mixer, &BoardModel::R36sV12),
            None
        );
    }

    #[test]
    fn parses_clk_summary_pcm_status_and_rk817_regmap() {
        let clk_v5 = "\
                                 enable  prepare  protect                                duty\n\
   clock                          count    count    count        rate   accuracy phase  cycle\n\
---------------------------------------------------------------------------------------------\n\
 clk_i2s1_out                         1        2        0    12288000          0     0  50000\n";
        let clk_header_v6 = "\
   clock                         enable_cnt  prepare_cnt  protect_cnt        rate   accuracy   phase  duty_cycle\n\
----------------------------------------------------------------------------------------------------------------\n\
 clk_i2s1_out                             1            1            0    11289600          0       0       50000\n";

        let c1 = parse_clk_i2s1_out(clk_v5).unwrap();
        assert_eq!(c1.enable_cnt, 1);
        assert_eq!(c1.rate_hz, 12_288_000);
        let c2 = parse_clk_i2s1_out(clk_header_v6).unwrap();
        assert_eq!(c2.enable_cnt, 1);
        assert_eq!(c2.rate_hz, 11_289_600);

        let pcm_running = parse_pcm_status(
            "state: RUNNING\ntrigger_time: 12.3\n",
            "format: S16_LE\nchannels: 2\nrate: 48000 (48000/1)\nperiod_size: 1024\nbuffer_size: 4096\n",
        );
        assert_eq!(pcm_running.state, "RUNNING");
        assert_eq!(pcm_running.rate_hz, Some(48_000));
        assert_eq!(pcm_running.format.as_deref(), Some("S16_LE"));
        assert_eq!(pcm_running.channels, Some(2));
        assert_eq!(parse_pcm_status("closed\n", "closed\n").state, "closed");

        let regmap = parse_rk817_registers(
            "00: 00\n15: 0f\n30: 02\n31: 10\n32: 10\n38: 00\n3d: e0\n40: a5\n47: 40\n4f: 21\n",
            None,
        );
        assert!(!regmap.registers.contains_key(&0x00));
        let sum = regmap.summarize();
        assert_eq!(sum.dtop_digen_0x15, Some(0x0f));
        assert_eq!(sum.apll_cfg5_0x47, Some(0x40));
        assert_eq!(sum.ahp_cfg0_0x3d, Some(0xe0));
        assert_eq!(sum.aclassd_cfg1_0x40, Some(0xa5));
        assert!((sum.dac_voll_db.unwrap() - (-6.0)).abs() < 0.01);
    }

    #[test]
    fn discovers_jack_event_nodes_and_captures_snapshot_and_restores_pmdown() {
        let tree = MockAudioTree::new("inspect");
        tree.write(
            "dt/compatible",
            b"gameconsole,r36max-1024\0rockchip,rk3326\0",
        );
        tree.write("dt/model", b"R36MAX2 (1024x768)\0");
        tree.write("asound/cards", b" 0 [R36MAX2]: simple-card - R36MAX2\n");
        tree.write("asound/card0/pcm0p/sub0/status", b"state: RUNNING\n");
        tree.write(
            "asound/card0/pcm0p/sub0/hw_params",
            b"format: S16_LE\nchannels: 2\nrate: 48000 (48000/1)\n",
        );
        tree.write(
            "debug/gpio",
            b"gpiochip2: GPIOs 64-95, gpio2:\n gpio-86 (|Headphones) in hi IRQ\ngpiochip3: GPIOs 96-127, gpio3:\n gpio-103 (|Internal Speakers) out hi\n",
        );
        tree.write(
            "debug/clk/clk_summary",
            b"clock enable_cnt prepare_cnt rate\n clk_i2s1_out 1 1 12288000\n",
        );
        tree.write("debug/regmap/0-0020/registers", b"15: 0f\n3d: e0\n47: 40\n");
        tree.write("snd_soc_core/pmdown_time", b"5000\n");
        tree.write(
            "proc/bus/input/devices",
            b"I: Bus=0019 Vendor=0001\nN: Name=\"R36MAX2 Headphones\"\nH: Handlers=event3\nB: EV=21\nB: SW=4\n",
        );

        let paths = tree.paths();
        let jack_nodes = discover_jack_nodes(&paths);
        assert_eq!(jack_nodes.len(), 1);
        assert_eq!(jack_nodes[0].event_name, "event3");

        let listener = JackListener::placeholder(true);
        let mixer = MixerState {
            playback_mux: Some(PlaybackMux::Hp),
            internal_speakers: Some(false),
            ..MixerState::default()
        };
        let report = inspect_hardware_with(&paths, 0, Some(&listener), Some(mixer), Some(true));
        assert_eq!(report.board, BoardModel::R36Max2);
        assert_eq!(report.jack_inserted, Some(true));
        assert_eq!(report.pmdown_time_ms, Some(5000));
        assert_eq!(report.clk_i2s1_out.as_ref().unwrap().rate_hz, 12_288_000);
        assert_eq!(
            report
                .gpio_hp_det
                .as_ref()
                .unwrap()
                .rk_pin_name()
                .as_deref(),
            Some("GPIO2_PC6")
        );
        assert_eq!(
            report
                .gpio_ext_amp
                .as_ref()
                .unwrap()
                .rk_pin_name()
                .as_deref(),
            Some("GPIO3_PA7")
        );

        write_snapshot_report(&paths.snapshot_log, &report).unwrap();
        let saved = fs::read_to_string(&paths.snapshot_log).unwrap();
        assert!(saved.contains("R36MAX2"));
        assert!(saved.contains("clk_i2s1_out: rate=12288000 Hz"));
        assert!(saved.contains("0x47 (APLL_CFG5       ) = 0x40"));

        {
            let mut session = AudioDiagSession::open(paths.clone(), 0);
            session.set_pmdown_time(150).unwrap();
            assert_eq!(read_pmdown_time(&paths), Some(150));
        }
        // Dropping AudioDiagSession restores pmdown_time back to 5000 ms.
        assert_eq!(read_pmdown_time(&paths), Some(5000));
    }

    #[test]
    fn synthesizes_valid_stereo_wav_headers_channels_and_prewarm() {
        let opts = SynthOptions {
            sample_rate: SampleRate::Hz44100,
            prewarm_ms: 150,
        };
        let left_frames = synthesize_stereo_frames(TestPattern::LeftChannel, opts);
        let prewarm_count = 44_100 * 150 / 1000;
        assert!(left_frames.len() > prewarm_count + 44_100);
        assert!(left_frames[..prewarm_count]
            .iter()
            .all(|&(l, r)| l == 0 && r == 0));
        assert!(left_frames[prewarm_count..].iter().any(|&(l, _)| l != 0));
        assert!(left_frames[prewarm_count..].iter().all(|&(_, r)| r == 0));

        let right_frames = synthesize_stereo_frames(
            TestPattern::RightChannel,
            SynthOptions {
                sample_rate: SampleRate::Hz48000,
                prewarm_ms: 0,
            },
        );
        assert!(right_frames.iter().all(|&(l, _)| l == 0));
        assert!(right_frames.iter().any(|&(_, r)| r != 0));

        let silence = synthesize_stereo_frames(
            TestPattern::Silence5s,
            SynthOptions {
                sample_rate: SampleRate::Hz16000,
                prewarm_ms: 0,
            },
        );
        assert_eq!(silence.len(), 80_000);
        assert!(silence.iter().all(|&(l, r)| l == 0 && r == 0));

        let wav = generate_wav(TestPattern::ConfirmChime, opts);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1);
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2);
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            44_100
        );
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(wav.len(), 44 + data_len as usize);
    }

    #[test]
    fn discovers_updates_and_restores_asoc_link_pmdown_time_paths() {
        let tree = MockAudioTree::new("pmdown-link");
        tree.write(
            "sys/class/sound/card0/device/rk817-hifi/pmdown_time",
            b"5000\n",
        );
        tree.write("sys/devices/platform/rk817-sound/pmdown_time", b"5000\n");
        tree.write(
            "sys/devices/platform/sound-dai/link0/pmdown_time",
            b"5000\n",
        );
        // Deliberately stale module parameter default to prove active link sysfs takes precedence.
        tree.write("snd_soc_core/pmdown_time", b"150\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Real Linux exposes `cardN/device` -> platform sound device and cyclic `subsystem` symlinks.
            let plat_dev = tree.root.join("sys/devices/platform/rk817-sound");
            let card1_dev = tree.root.join("sys/class/sound/card1/device");
            fs::create_dir_all(card1_dev.parent().unwrap()).unwrap();
            symlink(&plat_dev, &card1_dev).unwrap();
            symlink(&plat_dev, plat_dev.join("subsystem")).unwrap();
        }

        let paths = tree.paths();
        let discovered = discover_pmdown_time_paths(&paths, 0);
        assert_eq!(discovered.len(), 3);
        assert!(discovered[0].ends_with("card0/device/rk817-hifi/pmdown_time"));
        assert!(fs::canonicalize(&discovered[1])
            .unwrap()
            .ends_with("platform/rk817-sound/pmdown_time"));
        assert!(discovered[2].ends_with("platform/sound-dai/link0/pmdown_time"));
        assert_eq!(read_pmdown_time_for_card(&paths, 0), Some(5000));

        {
            let mut session = AudioDiagSession::open(paths.clone(), 0);
            assert_eq!(session.baseline().pmdown_time_ms, Some(5000));
            session.set_pmdown_time(150).unwrap();
            assert_eq!(
                read_optional_trimmed(
                    &tree
                        .root
                        .join("sys/class/sound/card0/device/rk817-hifi/pmdown_time")
                )
                .as_deref(),
                Some("150")
            );
            assert_eq!(
                read_optional_trimmed(
                    &tree
                        .root
                        .join("sys/devices/platform/rk817-sound/pmdown_time")
                )
                .as_deref(),
                Some("150")
            );
            assert_eq!(read_pmdown_time_for_card(&paths, 0), Some(150));
        }

        // Restoring returns both link attributes AND the fallback module param to their exact originals.
        assert_eq!(
            read_optional_trimmed(
                &tree
                    .root
                    .join("sys/class/sound/card0/device/rk817-hifi/pmdown_time")
            )
            .as_deref(),
            Some("5000")
        );
        assert_eq!(
            read_optional_trimmed(
                &tree
                    .root
                    .join("sys/devices/platform/rk817-sound/pmdown_time")
            )
            .as_deref(),
            Some("5000")
        );
        assert_eq!(
            read_optional_trimmed(&paths.pmdown_time).as_deref(),
            Some("150")
        );
    }

    #[test]
    fn saved_diagnostic_line_out_keeps_the_original_level_for_settings_reset() {
        use crate::audio_tuning::{reconcile_line_out_with_baseline, AudioTuning, LineOutCaps};

        let tree = MockAudioTree::new("line-out-reset");
        let path = tree.root.join("audio-line-out-baseline");
        let mut session = AudioDiagSession::open(tree.paths(), 0);
        session.line_out_reset_path = Some(path.clone());
        session.baseline.line_out_volume = Some(17);
        // The worker already applied the preview to ALSA when START arrives.
        let mut hw = 28_u8;
        session.line_out_modified = true;
        session
            .commit_tuning_baseline(Some(i64::from(hw)), None)
            .unwrap();
        assert_eq!(session.baseline().line_out_volume, Some(28));
        assert!(!session.line_out_modified);
        session.restore().unwrap();
        drop(session);

        // Leaving diagnostics reapplies the saved tuning, then Settings clears it.
        let caps = LineOutCaps::from_hw_with_board(0, 31, None, Some(28), None).unwrap();
        let saved = AudioTuning {
            line_out_level: Some(28),
            ..AudioTuning::default()
        };
        for (tuning, expected) in [(saved, 28), (AudioTuning::default(), 17)] {
            reconcile_line_out_with_baseline(&caps, hw, tuning, false, &path, |level| {
                hw = level;
                Ok::<_, ()>(())
            })
            .unwrap();
            assert_eq!(hw, expected);
        }
        assert!(!path.exists());
    }

    #[test]
    fn diagnostic_saves_preserve_an_earlier_settings_override_baseline() {
        use crate::audio_tuning::{capture_line_out_baseline, read_line_out_baseline};

        let tree = MockAudioTree::new("line-out-repeat");
        let path = tree.root.join("audio-line-out-baseline");
        let mut session = AudioDiagSession::open(tree.paths(), 0);
        session.line_out_reset_path = Some(path.clone());
        session.baseline.line_out_volume = Some(24);
        session.commit_tuning_baseline(None, Some(4.0)).unwrap();
        assert!(!path.exists());

        // Settings changed 19 to 24 before diagnostics opened.
        capture_line_out_baseline(&path, 19);
        for level in [26, 29] {
            session.line_out_modified = true;
            session.commit_tuning_baseline(Some(level), None).unwrap();
            assert_eq!(session.baseline().line_out_volume, Some(level));
            assert_eq!(read_line_out_baseline(&path), Some(19));
        }
    }

    #[test]
    fn restore_reconciles_route_with_live_jack_state_when_jack_service_active() {
        let tree = MockAudioTree::new("jack-reconcile");
        tree.write("dt/compatible", b"gameconsole,r36s-v30\0rockchip,rk3326\0");
        tree.write("dt/model", b"R36S V30\0");
        let paths = tree.paths();

        let make_session =
            |baseline: AudioBaseline,
             mux_modified: bool,
             speakers_modified: bool,
             jack_service_paused: bool| AudioDiagSession {
                paths: paths.clone(),
                baseline,
                line_out_reset_path: None,
                pmdown_baselines: Vec::new(),
                mux_modified,
                speakers_modified,
                speaker_modified: false,
                master_modified: false,
                dac_modified: false,
                line_out_modified: false,
                headphone_modified: false,
                boost_modified: false,
                current_boost_db: 0.0,
                pmdown_modified: false,
                jack_service_paused,
                gpio3_pa7_override: None,
                jack_listener: None,
                #[cfg(target_os = "linux")]
                pw_suspend: None,
                playback: PlaybackRunner::new(paths.wav_temp_dir.clone()),
            };

        // Case 1 (V30): Entered with headphones (HP), switched to SPK, unplugged headphones, exited ->
        // reconciles to Speaker (SPK) instead of writing stale HP back.
        let mut session = make_session(
            AudioBaseline {
                card: 0,
                playback_mux: Some(PlaybackMux::Hp),
                internal_speakers: None,
                master_volume: Some(195),
                pmdown_time_ms: Some(150),
                jack_service_was_active: Some(true),
                ..AudioBaseline::default()
            },
            true,
            false,
            false,
        );
        let mut mux_calls = Vec::new();
        let mut spk_calls = Vec::new();
        let mut ops = RestoreOps {
            write_sysfs: &mut |_, _| Ok(()),
            set_mux: &mut |_card, mux| {
                mux_calls.push(mux.clone());
                Ok(())
            },
            set_speakers: &mut |_card, on| {
                spk_calls.push(on);
                Ok(())
            },
            set_master: &mut |_, _| Ok(()),
            set_jack_running: &mut |_| Ok(()),
            is_jack_active: &mut || Some(true),
            query_jack_inserted: &mut |_| Some(false),
        };
        session.restore_with(&mut ops).unwrap();
        assert_eq!(mux_calls, vec![PlaybackMux::Spk]);
        assert!(spk_calls.is_empty());

        // Case 2 (Max2): Entered with headphones (Internal Speakers = false), paused jack service,
        // unplugged headphones while paused, exited -> restarts jack service and reconciles speakers ON + HP mux.
        tree.write(
            "dt/compatible",
            b"gameconsole,r36max-1024\0rockchip,rk3326\0",
        );
        tree.write("dt/model", b"R36MAX2 (1024x768)\0");
        let mut max2_session = make_session(
            AudioBaseline {
                card: 0,
                playback_mux: Some(PlaybackMux::Hp),
                internal_speakers: Some(false),
                master_volume: Some(195),
                pmdown_time_ms: Some(150),
                jack_service_was_active: Some(true),
                ..AudioBaseline::default()
            },
            true,
            true,
            true,
        );
        mux_calls.clear();
        spk_calls.clear();
        let mut jack_resumed = false;
        let mut ops_max2 = RestoreOps {
            write_sysfs: &mut |_, _| Ok(()),
            set_mux: &mut |_card, mux| {
                mux_calls.push(mux.clone());
                Ok(())
            },
            set_speakers: &mut |_card, on| {
                spk_calls.push(on);
                Ok(())
            },
            set_master: &mut |_, _| Ok(()),
            set_jack_running: &mut |running| {
                jack_resumed = running;
                Ok(())
            },
            is_jack_active: &mut || Some(true),
            query_jack_inserted: &mut |_| Some(false),
        };
        max2_session.restore_with(&mut ops_max2).unwrap();
        assert!(jack_resumed);
        assert_eq!(mux_calls, vec![PlaybackMux::Hp]);
        assert_eq!(spk_calls, vec![true]);

        // Case 3: When jack service is inactive OR live jack cannot be queried, restore entry-time HP.
        tree.write("dt/compatible", b"gameconsole,r36s-v30\0rockchip,rk3326\0");
        let mut inactive_session = make_session(
            AudioBaseline {
                card: 0,
                playback_mux: Some(PlaybackMux::Hp),
                internal_speakers: None,
                master_volume: Some(195),
                pmdown_time_ms: Some(150),
                jack_service_was_active: Some(false),
                ..AudioBaseline::default()
            },
            true,
            false,
            false,
        );
        mux_calls.clear();
        let mut ops_inactive = RestoreOps {
            write_sysfs: &mut |_, _| Ok(()),
            set_mux: &mut |_card, mux| {
                mux_calls.push(mux.clone());
                Ok(())
            },
            set_speakers: &mut |_, _| Ok(()),
            set_master: &mut |_, _| Ok(()),
            set_jack_running: &mut |_| Ok(()),
            is_jack_active: &mut || Some(false),
            query_jack_inserted: &mut |_| Some(false),
        };
        inactive_session.restore_with(&mut ops_inactive).unwrap();
        assert_eq!(mux_calls, vec![PlaybackMux::Hp]);

        let mut unreadable_jack_session = make_session(
            AudioBaseline {
                card: 0,
                playback_mux: Some(PlaybackMux::Hp),
                internal_speakers: None,
                master_volume: Some(195),
                pmdown_time_ms: Some(150),
                jack_service_was_active: Some(true),
                ..AudioBaseline::default()
            },
            true,
            false,
            false,
        );
        mux_calls.clear();
        let mut ops_unreadable = RestoreOps {
            write_sysfs: &mut |_, _| Ok(()),
            set_mux: &mut |_card, mux| {
                mux_calls.push(mux.clone());
                Ok(())
            },
            set_speakers: &mut |_, _| Ok(()),
            set_master: &mut |_, _| Ok(()),
            set_jack_running: &mut |_| Ok(()),
            is_jack_active: &mut || Some(true),
            query_jack_inserted: &mut |_| None,
        };
        unreadable_jack_session
            .restore_with(&mut ops_unreadable)
            .unwrap();
        assert_eq!(mux_calls, vec![PlaybackMux::Hp]);
    }

    #[test]
    fn parses_allwinner_mixer_audio_clock_and_dual_tone_loud_pattern() {
        let raw = "\
Simple mixer control 'Line Out',0
  Capabilities: pvolume pvolume-joined pswitch pswitch-joined
  Limits: Playback 0 - 31
  Mono: Playback 28 [90%] [-4.50dB] [on]
Simple mixer control 'DAC',0
  Capabilities: pvolume
  Limits: Playback 0 - 63
  Front Left: Playback 63 [100%] [0.00dB]
Simple mixer control 'Speaker',0
  Capabilities: pswitch pswitch-joined
  Mono: Playback [on]
Simple mixer control 'Headphone',0
  Capabilities: pvolume
  Limits: Playback 0 - 7
  Front Left: Playback 7 [100%] [0.00dB]
";
        let mixer = parse_amixer_scontents(raw);
        assert_eq!(mixer.line_out.as_ref().map(|v| (v.value, v.max, v.db)), Some((28, 31, Some(-4.5))));
        assert_eq!(mixer.dac.as_ref().map(|v| (v.value, v.max)), Some((63, 63)));
        assert_eq!(mixer.speaker, Some(true));
        assert_eq!(mixer.headphone.as_ref().map(|v| (v.value, v.max)), Some((7, 7)));

        let clk = "clock enable_cnt prepare_cnt rate\n  codec-dac 1 1 24576000\n";
        let parsed_clk = parse_audio_clock(clk).expect("codec-dac clock");
        assert_eq!((parsed_clk.name.as_str(), parsed_clk.rate_hz), ("codec-dac", 24_576_000));

        assert_eq!(AlsaDevice::PlugHw0_0.as_aplay_arg_for_card(1), "plughw:1,0");
        assert_eq!(AlsaDevice::Hw0_0.as_aplay_arg_for_card(2), "hw:2,0");
        assert_eq!(AlsaDevice::Default.as_aplay_arg_for_card(2), "default");

        let frames = synthesize_stereo_frames(TestPattern::DualToneLoud, SynthOptions::default());
        assert_eq!(frames.len(), 48_000 * 3);
        let peak = frames
            .iter()
            .map(|&(l, r)| l.unsigned_abs().max(r.unsigned_abs()))
            .max()
            .unwrap_or(0);
        assert!(peak > 27_000 && peak < i16::MAX as u16, "unexpected peak {peak}");

        // Reconciling Line Out on diagnostic restore must never attenuate plugged-in
        // headphones and must reapply speaker trim if headphones were unplugged mid-session.
        assert_eq!(line_out_restore_mode(Some(false), Some(true)), Some(true));
        assert_eq!(line_out_restore_mode(None, Some(true)), Some(true));
        assert_eq!(line_out_restore_mode(Some(true), Some(false)), Some(false));
        assert_eq!(line_out_restore_mode(Some(false), Some(false)), None);
        assert_eq!(line_out_restore_mode(Some(false), None), None);

        // Committing a snapped boost (e.g. +5 dB -> +4 dB) updates both live
        // current_boost_db and baseline and clears boost_modified.
        let mut session = AudioDiagSession::open(
            AudioPaths {
                asound_dir: PathBuf::from("/nonexistent/asound"),
                ..AudioPaths::default()
            },
            0,
        );
        session.set_boost_gain_db(5.0).unwrap();
        assert!(session.boost_modified);
        assert_eq!(session.current_boost_db, 5.0);
        session.commit_tuning_baseline(None, Some(4.0)).unwrap();
        assert!(!session.boost_modified);
        assert_eq!(session.current_boost_db, 4.0);
        assert_eq!(session.baseline.boost_gain_db, Some(4.0));
    }
}
