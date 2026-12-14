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
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use crate::audio_route::{USB_SOFTVOL_CONTROL, USB_SOFTVOL_CTL_NAME};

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

/// Equal steps in decibels sound equally large: 0 is silent, and above it the
/// level runs evenly from `top - span` to `top`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    pub top: f32,
    pub span: f32,
}

impl Curve {
    /// Full volume stays this far below the onboard control's maximum: the
    /// R36S's speaker distorts at its 0 dB.
    pub const HEADROOM_DB: f32 = 10.0;
    /// USB Audio DACs/headsets have clean 0 dB full scale and often narrow dB
    /// ranges, so they use no artificial speaker headroom.
    pub const USB_HEADROOM_DB: f32 = 0.0;
    /// The widest range used. The R36S's `Master` spans 95 dB, half of it
    /// too quiet to hear.
    pub const SPAN_DB: f32 = 40.0;
    /// A narrower usable range is set by percentage instead.
    pub const MIN_SPAN_DB: f32 = 12.0;

    /// The curve for an onboard control from `min` to `max` dB (with speaker
    /// headroom).
    pub fn new(min: f32, max: f32) -> Option<Curve> {
        Self::new_with_headroom(min, max, Self::HEADROOM_DB)
    }

    /// The curve for a control from `min` to `max` dB with explicit `headroom_db`.
    pub fn new_with_headroom(min: f32, max: f32, headroom_db: f32) -> Option<Curve> {
        let top = max - headroom_db;
        let span = Curve::SPAN_DB.min(top - min);
        (span >= Curve::MIN_SPAN_DB).then_some(Curve { top, span })
    }

    /// The decibels for a 0–1 level, or None for silence at 0.
    pub fn db(self, value: f32) -> Option<f32> {
        (value > 0.0).then(|| self.top - self.span * (1.0 - value.min(1.0)))
    }

    /// The 0–1 level for decibels; louder than the top reads as 1.
    pub fn level(self, db: f32) -> f32 {
        (1.0 - (self.top - db) / self.span).clamp(0.0, 1.0)
    }
}

/// Returns whether a playback control name represents microphone sidetone /
/// capture / auxiliary monitoring rather than primary audio output.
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
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    for fd in stdout.iter().map(AsRawFd::as_raw_fd).chain(stderr.iter().map(AsRawFd::as_raw_fd)) {
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
    }
    struct PidFd(libc::c_int);
    impl Drop for PidFd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe { libc::close(self.0) };
            }
        }
    }
    let mut pidfd = {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0 as libc::c_uint) };
        (fd >= 0).then(|| PidFd(fd as libc::c_int))
    };

    let drain = |file: &mut std::process::ChildStdout, buf: &mut Vec<u8>| -> bool {
        let mut chunk = [0u8; 4096];
        loop {
            match file.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
    };
    let drain_err = |file: &mut std::process::ChildStderr, buf: &mut Vec<u8>| -> bool {
        let mut chunk = [0u8; 4096];
        loop {
            match file.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
    };

    let mut out_bytes = Vec::new();
    let mut err_bytes = Vec::new();
    let mut exit_status = None;
    let deadline = Instant::now() + limit;

    while stdout.is_some() || stderr.is_some() || exit_status.is_none() {
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} did not finish in {} s", limit.as_secs()));
        }
        let rem_ms = deadline.saturating_duration_since(now).as_millis().min(i32::MAX as u128) as i32;
        let mut fds = [libc::pollfd { fd: -1, events: 0, revents: 0 }; 3];
        let mut nfds = 0usize;
        let out_idx = stdout.as_ref().map(|f| {
            let i = nfds;
            fds[i] = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            nfds += 1;
            i
        });
        let err_idx = stderr.as_ref().map(|f| {
            let i = nfds;
            fds[i] = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            nfds += 1;
            i
        });
        let pid_idx = if exit_status.is_none() {
            pidfd.as_ref().map(|p| {
                let i = nfds;
                fds[i] = libc::pollfd { fd: p.0, events: libc::POLLIN, revents: 0 };
                nfds += 1;
                i
            })
        } else {
            None
        };
        let timeout = if nfds == 0 {
            rem_ms.min(5).max(1)
        } else if exit_status.is_none() && pid_idx.is_none() {
            rem_ms.min(20).max(1)
        } else {
            rem_ms.max(1)
        };
        if nfds > 0 {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds as libc::nfds_t, timeout) };
            if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
        } else {
            std::thread::sleep(Duration::from_millis(timeout as u64));
        }
        if let Some(i) = out_idx {
            if fds[i].revents != 0 {
                if let Some(ref mut f) = stdout {
                    if !drain(f, &mut out_bytes) {
                        stdout = None;
                    }
                }
            }
        }
        if let Some(i) = err_idx {
            if fds[i].revents != 0 {
                if let Some(ref mut f) = stderr {
                    if !drain_err(f, &mut err_bytes) {
                        stderr = None;
                    }
                }
            }
        }
        let check_exit = exit_status.is_none()
            && (pid_idx.is_some_and(|i| fds[i].revents != 0)
                || pid_idx.is_none()
                || (stdout.is_none() && stderr.is_none()));
        if check_exit {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    pidfd = None;
                    if let Some(ref mut f) = stdout {
                        if !drain(f, &mut out_bytes) {
                            stdout = None;
                        }
                    }
                    if let Some(ref mut f) = stderr {
                        if !drain_err(f, &mut err_bytes) {
                            stderr = None;
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => return Err(format!("{program}: {e}")),
            }
        }
    }

    let status = exit_status.unwrap();
    let out = String::from_utf8_lossy(&out_bytes).into_owned();
    let err = String::from_utf8_lossy(&err_bytes).into_owned();
    if status.success() {
        Ok(out)
    } else {
        let msg = if err.trim().is_empty() { out.trim() } else { err.trim() };
        Err(if msg.is_empty() { format!("{program} failed ({status})") } else { msg.to_string() })
    }
}

#[cfg(target_os = "linux")]
struct Amixer {
    card: String,
    control: String,
    curve: Option<Curve>,
}

#[cfg(target_os = "linux")]
impl Amixer {
    fn detect_for_card(card: &str, headroom_db: f32) -> Result<Amixer, AudioMissing> {
        let cards = fs::read_to_string(Path::new("/proc/asound/cards")).unwrap_or_default();
        let cards = cards.trim();
        if cards.is_empty() || cards.contains("no soundcards") {
            return Err(AudioMissing::NoHardware);
        }
        if !on_path("amixer") {
            return Err(AudioMissing::NoService("alsa-utils"));
        }
        let names = match run_for(Duration::from_secs(5), "amixer", &["-c", card, "scontents"]) {
            Ok(out) => {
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
        let curve = [
            format!("name={control} Playback Volume"),
            format!("name={control} Volume"),
            format!("name={control}"),
        ]
        .iter()
        .find_map(|id| {
            run_for(Duration::from_secs(5), "amixer", &["-c", card, "cget", id])
                .ok()
                .and_then(|out| db_range(&out))
        })
        .and_then(|(min, max)| Curve::new_with_headroom(min, max, headroom_db));
        Ok(Amixer {
            card: card.to_string(),
            control,
            curve,
        })
    }
}

#[cfg(target_os = "linux")]
impl VolumeLevel for Amixer {
    fn get(&mut self) -> Option<f32> {
        let out = run_for(Duration::from_secs(5), "amixer", &["-c", &self.card, "sget", &self.control]).ok()?;
        if amixer_playback_muted(&out) {
            return Some(0.0);
        }
        let pct = bracket(&out, "%]")?;
        match (self.curve, bracket(&out, "dB]")) {
            (Some(_), Some(_)) if pct == 0.0 => Some(0.0),
            (Some(curve), Some(db)) => Some(curve.level(db)),
            _ => Some(pct / 100.0),
        }
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        let level = match self.curve {
            _ if value <= 0.0 => "0%".into(),
            Some(curve) => format!("{:.2}dB", curve.db(value).unwrap_or(curve.top)),
            None => format!("{}%", (value * 100.0).round() as u32),
        };
        let sw = if value <= 0.0 { "mute" } else { "unmute" };
        run_for(
            Duration::from_secs(5),
            "amixer",
            &["-q", "-c", &self.card, "--", "sset", &self.control, &level, sw],
        )
        .or_else(|_| {
            run_for(
                Duration::from_secs(5),
                "amixer",
                &["-q", "-c", &self.card, "--", "sset", &self.control, &level],
            )
        })
        .map(|_| ())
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
    curve: Option<Curve>,
    has_switch: bool,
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

    fn detect_for_card(card: &str, headroom_db: f32) -> Option<AlsaMixer> {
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
                let mut cur = fn_first(mixer);
                while !cur.is_null() {
                    if fn_has_vol(cur) != 0 {
                        let ptr = fn_name(cur);
                        if !ptr.is_null() {
                            if let Ok(name) = CStr::from_ptr(ptr).to_str() {
                                candidates.push((name.to_string(), cur));
                            }
                        }
                    }
                    cur = fn_next(cur);
                }
                let names: Vec<String> = candidates.iter().map(|(n, _)| n.clone()).collect();
                let elem = select_playback_control(&names).map(|i| candidates[i].1);
                let Some(elem) = elem else {
                    fn_close(mixer);
                    return None;
                };
                let (mut raw_min, mut raw_max) = (0 as libc::c_long, 0 as libc::c_long);
                if fn_vol_range(elem, &mut raw_min, &mut raw_max) < 0 || raw_max <= raw_min {
                    fn_close(mixer);
                    return None;
                }
                let (mut db_min, mut db_max) = (0 as libc::c_long, 0 as libc::c_long);
                let curve = if fn_db_range(elem, &mut db_min, &mut db_max) == 0 {
                    Curve::new_with_headroom(db_min as f32 / 100.0, db_max as f32 / 100.0, headroom_db)
                } else {
                    None
                };
                let has_switch = fn_has_switch.is_some_and(|f| f(elem) != 0);
                Some(AlsaMixer {
                    lib,
                    mixer,
                    elem,
                    raw_min,
                    raw_max,
                    curve,
                    has_switch,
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
}

#[cfg(target_os = "linux")]
impl VolumeLevel for AlsaMixer {
    fn get(&mut self) -> Option<f32> {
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
            if let Some(curve) = self.curve {
                let mut centi_db: libc::c_long = 0;
                if (self.fn_get_db)(self.elem, 0, &mut centi_db) == 0 {
                    return Some(curve.level(centi_db as f32 / 100.0));
                }
            }
            Some(((raw - self.raw_min) as f32 / (self.raw_max - self.raw_min) as f32).clamp(0.0, 1.0))
        }
    }

    fn set(&mut self, value: f32) -> Result<(), String> {
        unsafe {
            let v = value.clamp(0.0, 1.0);
            if v <= 0.0 {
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
            if let Some(curve) = self.curve {
                let db = curve.db(v).unwrap_or(curve.top);
                let centi_db = (db * 100.0).round() as libc::c_long;
                let rc = (self.fn_set_db_all)(self.elem, centi_db, 0);
                if rc == 0 {
                    return Ok(());
                }
            }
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
/// Bluetooth routes), used for once-per-boot restoration.
pub fn set_onboard_volume(value: f32) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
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
        if let Ok(mut mixer) = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB) {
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

/// Opens and closes ALSA's `"default"` playback PCM once so a freshly configured
/// `softvol` control (`Gizlet USB`) is materialized in kernel ALSA immediately
/// before the first app opens audio. Applies any persisted per-`usbid` volume,
/// or initializes newly created controls to 70%.
pub fn materialize_softvol_default(card: u32, saved: Option<crate::device_levels::SavedVolume>) {
    #[cfg(target_os = "linux")]
    {
        let existed = list_card_playback_volume_controls(card)
            .is_some_and(|names| names.iter().any(|n| n == USB_SOFTVOL_CONTROL));
        unsafe {
            let Ok(lib_name) = CString::new("libasound.so.2") else { return };
            let lib = libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if !lib.is_null() {
                type FreeCfgFn = unsafe extern "C" fn() -> libc::c_int;
                type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, *const libc::c_char, libc::c_int, libc::c_int) -> libc::c_int;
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
        if let Some(target) = initial_usb_softvol_level(existed, saved) {
            let card_s = card.to_string();
            if let Ok(mut mixer) = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB) {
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
enum HardwareMixer {
    Direct(AlsaMixer),
    Cli(Amixer),
}

#[cfg(target_os = "linux")]
impl HardwareMixer {
    fn detect_for_card(card: &str, headroom_db: f32) -> Result<HardwareMixer, AudioMissing> {
        let cards = fs::read_to_string(Path::new("/proc/asound/cards")).unwrap_or_default();
        let cards = cards.trim();
        if cards.is_empty() || cards.contains("no soundcards") {
            return Err(AudioMissing::NoHardware);
        }
        if let Some(direct) = AlsaMixer::detect_for_card(card, headroom_db) {
            return Ok(HardwareMixer::Direct(direct));
        }
        Amixer::detect_for_card(card, headroom_db).map(HardwareMixer::Cli)
    }

    fn detect_onboard() -> Result<(u32, HardwareMixer), AudioMissing> {
        let card = crate::usb_audio::onboard_card();
        let card_s = card.to_string();
        Self::detect_for_card(&card_s, Curve::HEADROOM_DB).map(|m| (card, m))
    }
}

#[cfg(target_os = "linux")]
impl VolumeLevel for HardwareMixer {
    fn get(&mut self) -> Option<f32> {
        match self {
            HardwareMixer::Direct(m) => m.get(),
            HardwareMixer::Cli(m) => m.get(),
        }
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
            HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB)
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
                if let Ok(m) = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB) {
                    self.usb = Some((u.card, u.usbid, m));
                }
            }
        } else {
            self.usb = None;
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
            let m = HardwareMixer::detect_for_card(&card_s, Curve::USB_HEADROOM_DB).ok()?;
            self.usb = Some((card, usbid.to_string(), m));
        }
        self.usb.as_mut().map(|(_, _, m)| m)
    }

    fn onboard_mixer_mut(&mut self) -> Option<&mut HardwareMixer> {
        let card = crate::usb_audio::onboard_card();
        let matches = self.onboard.as_ref().is_some_and(|(c, _)| *c == card);
        if !matches {
            self.onboard = HardwareMixer::detect_for_card(&card.to_string(), Curve::HEADROOM_DB)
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

        let curve = Curve::new(-95.0, 0.0).unwrap();
        assert_eq!(curve, Curve { top: -10.0, span: 40.0 });
        assert_eq!(curve.db(0.0), None);
        assert_eq!(curve.db(1.0), Some(-10.0));
        assert_eq!(curve.db(0.5), Some(-30.0));
        assert_eq!(curve.level(-10.0), 1.0);
        assert_eq!(curve.level(0.0), 1.0);
        assert_eq!(curve.level(-30.0), 0.5);
        assert_eq!(curve.level(-50.0), 0.0);
        assert_eq!(curve.level(-95.0), 0.0);

        // USB Audio DAC uses 0 dB headroom so full scale is not attenuated by -10 dB.
        let usb_curve = Curve::new_with_headroom(-45.0, 0.0, Curve::USB_HEADROOM_DB).unwrap();
        assert_eq!(usb_curve, Curve { top: 0.0, span: 40.0 });
        assert_eq!(usb_curve.db(1.0), Some(0.0));
        assert_eq!(usb_curve.db(0.5), Some(-20.0));

        assert_eq!(Curve::new(-20.0, 0.0), None);
        assert_eq!(Curve::new_with_headroom(-20.0, 0.0, Curve::USB_HEADROOM_DB), Some(Curve { top: 0.0, span: 20.0 }));
        assert_eq!(Curve::new(-30.0, 0.0), Some(Curve { top: -10.0, span: 20.0 }));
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
