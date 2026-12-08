//! ALSA loopback capture (`snd-aloop` on card 4) and `/run/gizlet-asound.conf`
//! audio routing for screen casting.
//!
//! When the running kernel lacks `snd-aloop` (cards updated only via Launcher
//! OTA before a card reflash), casting gracefully degrades to video-only and
//! leaves `/run/gizlet-asound.conf` untouched so handheld audio keeps playing.

use crate::bluetooth::ASOUND_CONF;
use crate::cast::CastAudioMode;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

pub const CAST_ASOUND_MARKER: &str = "# Written by gizlet-castd:";
const LOOPBACK_CARD_PROC: &str = "/proc/asound/Loopback";

/// Returns whether the rendered `/run/gizlet-asound.conf` was written by `gizlet-castd`.
pub fn is_cast_asound_conf(text: &str) -> bool {
    text.lines().any(|line| line.starts_with(CAST_ASOUND_MARKER))
}

/// Renders `/run/gizlet-asound.conf` for an active cast session.
/// - `TvOnly`: mixes all apps into `hw:Loopback,0,0` (44.1 kHz S16_LE stereo).
/// - `Both`: duplicates output to both onboard `card0` (`dmix`) and `Loopback,0,0`.
pub fn asound_conf_content(device_name: &str, mode: CastAudioMode) -> String {
    let clean: String = device_name.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    match mode {
        CastAudioMode::TvOnly => format!(
            "{CAST_ASOUND_MARKER} sound goes to {clean}.\n\
             pcm.gizlet_cast_in {{\n\
                 type dmix\n\
                 ipc_key 4096\n\
                 ipc_perm 0666\n\
                 slave {{\n\
                     pcm \"hw:Loopback,0,0\"\n\
                     rate 44100\n\
                     channels 2\n\
                     format S16_LE\n\
                     period_size 352\n\
                     buffer_size 1408\n\
                 }}\n\
             }}\n\
             pcm.!default {{\n\
                 type plug\n\
                 slave.pcm \"gizlet_cast_in\"\n\
             }}\n"
        ),
        CastAudioMode::Both => format!(
            "{CAST_ASOUND_MARKER} sound goes to {clean} and handheld.\n\
             pcm.gizlet_cast_loop {{\n\
                 type dmix\n\
                 ipc_key 4096\n\
                 ipc_perm 0666\n\
                 slave {{\n\
                     pcm \"hw:Loopback,0,0\"\n\
                     rate 44100\n\
                     channels 2\n\
                     format S16_LE\n\
                     period_size 352\n\
                     buffer_size 1408\n\
                 }}\n\
             }}\n\
             pcm.gizlet_cast_local {{\n\
                 type dmix\n\
                 ipc_key 4097\n\
                 ipc_perm 0666\n\
                 slave {{\n\
                     pcm \"hw:0,0\"\n\
                     rate 44100\n\
                     channels 2\n\
                     format S16_LE\n\
                 }}\n\
             }}\n\
             pcm.gizlet_cast_multi {{\n\
                 type multi\n\
                 slaves.a {{ pcm \"gizlet_cast_local\" channels 2 }}\n\
                 slaves.b {{ pcm \"gizlet_cast_loop\" channels 2 }}\n\
                 bindings.0 {{ slave a channel 0 }}\n\
                 bindings.1 {{ slave a channel 1 }}\n\
                 bindings.2 {{ slave b channel 0 }}\n\
                 bindings.3 {{ slave b channel 1 }}\n\
             }}\n\
             pcm.gizlet_cast_route {{\n\
                 type route\n\
                 slave.pcm \"gizlet_cast_multi\"\n\
                 ttable.0.0 1\n\
                 ttable.1.1 1\n\
                 ttable.0.2 1\n\
                 ttable.1.3 1\n\
             }}\n\
             pcm.!default {{\n\
                 type plug\n\
                 slave.pcm \"gizlet_cast_route\"\n\
             }}\n"
        ),
    }
}

/// Ensures `snd-aloop` is loaded on demand and returns true when the ALSA
/// Loopback card is available.
pub fn ensure_loopback_available() -> bool {
    if Path::new(LOOPBACK_CARD_PROC).exists() {
        return true;
    }
    let _ = Command::new("modprobe").arg("snd-aloop").status();
    Path::new(LOOPBACK_CARD_PROC).exists()
}

/// Checks whether `snd-aloop` is already loaded or present in `/usr/lib/modules`.
pub fn loopback_supported() -> bool {
    if Path::new(LOOPBACK_CARD_PROC).exists() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(rel) = fs::read_to_string("/proc/sys/kernel/osrelease") {
            let rel = rel.trim();
            let base = Path::new("/usr/lib/modules").join(rel);
            for suffix in ["kernel/sound/drivers/snd-aloop.ko", "kernel/sound/drivers/snd-aloop.ko.zst", "kernel/sound/drivers/snd-aloop.ko.xz"] {
                if base.join(suffix).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

/// Writes `/run/gizlet-asound.conf` for the active cast session.
pub fn apply_route(device_name: &str, mode: CastAudioMode) -> io::Result<()> {
    apply_route_at(Path::new(ASOUND_CONF), device_name, mode)
}

pub fn apply_route_at(path: &Path, device_name: &str, mode: CastAudioMode) -> io::Result<()> {
    let content = asound_conf_content(device_name, mode);
    crate::write_atomic(path, content.as_bytes())
}

/// Restores `/run/gizlet-asound.conf` after casting stops (returning to a
/// connected Bluetooth A2DP speaker if present, or deleting the file to use
/// the onboard speaker/headphone jack).
pub fn restore_route(device_dir: &Path) {
    // Only overwrite if the current file still belongs to gizlet-castd.
    if let Ok(text) = fs::read_to_string(ASOUND_CONF) {
        if !is_cast_asound_conf(&text) {
            return;
        }
    }
    let _ = crate::bluetooth::sync_audio_output_force(device_dir, None);
}

/// Linux ALSA capture handle dynamically loaded from Runtime 1's `libasound.so.2`.
#[cfg(target_os = "linux")]
pub struct LoopbackCapture {
    lib: *mut libc::c_void,
    pcm: *mut libc::c_void,
    snd_pcm_readi: unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, libc::c_ulong) -> libc::c_long,
    snd_pcm_prepare: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    snd_pcm_close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
}

#[cfg(target_os = "linux")]
unsafe impl Send for LoopbackCapture {}

#[cfg(target_os = "linux")]
impl LoopbackCapture {
    pub fn open() -> Result<Self, String> {
        use std::ffi::CString;

        let lib_name = CString::new("libasound.so.2").unwrap();
        let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("cannot load libasound.so.2".into());
        }

        unsafe fn load_sym<T>(lib: *mut libc::c_void, name: &str) -> Result<T, String> {
            let c = CString::new(name).unwrap();
            let ptr = libc::dlsym(lib, c.as_ptr());
            if ptr.is_null() {
                return Err(format!("missing symbol {name} in libasound.so.2"));
            }
            Ok(std::mem::transmute_copy(&ptr))
        }

        type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, *const libc::c_char, libc::c_int, libc::c_int) -> libc::c_int;
        type SetParamsFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int, libc::c_int, libc::c_uint, libc::c_uint, libc::c_int, libc::c_uint) -> libc::c_int;
        type ReadiFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, libc::c_ulong) -> libc::c_long;
        type PrepareFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;

        let (snd_pcm_open, snd_pcm_set_params, snd_pcm_readi, snd_pcm_prepare, snd_pcm_close) = unsafe {
            let open = match load_sym::<OpenFn>(lib, "snd_pcm_open") {
                Ok(f) => f,
                Err(e) => {
                    libc::dlclose(lib);
                    return Err(e);
                }
            };
            let set_params = match load_sym::<SetParamsFn>(lib, "snd_pcm_set_params") {
                Ok(f) => f,
                Err(e) => {
                    libc::dlclose(lib);
                    return Err(e);
                }
            };
            let readi = match load_sym::<ReadiFn>(lib, "snd_pcm_readi") {
                Ok(f) => f,
                Err(e) => {
                    libc::dlclose(lib);
                    return Err(e);
                }
            };
            let prepare = match load_sym::<PrepareFn>(lib, "snd_pcm_prepare") {
                Ok(f) => f,
                Err(e) => {
                    libc::dlclose(lib);
                    return Err(e);
                }
            };
            let close = match load_sym::<CloseFn>(lib, "snd_pcm_close") {
                Ok(f) => f,
                Err(e) => {
                    libc::dlclose(lib);
                    return Err(e);
                }
            };
            (open, set_params, readi, prepare, close)
        };

        let dev = CString::new("hw:Loopback,1,0").unwrap();
        let mut pcm: *mut libc::c_void = std::ptr::null_mut();
        // SND_PCM_STREAM_CAPTURE = 1, mode = 0 (blocking)
        let rc = unsafe { snd_pcm_open(&mut pcm, dev.as_ptr(), 1, 0) };
        if rc < 0 || pcm.is_null() {
            unsafe { libc::dlclose(lib) };
            return Err(format!("snd_pcm_open(hw:Loopback,1,0) failed ({rc})"));
        }

        // SND_PCM_FORMAT_S16_LE = 2, SND_PCM_ACCESS_RW_INTERLEAVED = 3, 2 ch, 44100 Hz, latency 32000 us
        let rc = unsafe { snd_pcm_set_params(pcm, 2, 3, 2, 44_100, 1, 32_000) };
        if rc < 0 {
            unsafe {
                snd_pcm_close(pcm);
                libc::dlclose(lib);
            }
            return Err(format!("snd_pcm_set_params failed ({rc})"));
        }

        Ok(LoopbackCapture {
            lib,
            pcm,
            snd_pcm_readi,
            snd_pcm_prepare,
            snd_pcm_close,
        })
    }

    /// Reads `frames` stereo S16LE frames into `buf` (`buf.len() >= frames * 4`).
    pub fn read_frames(&mut self, buf: &mut [u8], frames: usize) -> Result<usize, i32> {
        let mut done = 0usize;
        while done < frames {
            let ptr = unsafe { buf.as_mut_ptr().add(done * 4) } as *mut libc::c_void;
            let n = unsafe { (self.snd_pcm_readi)(self.pcm, ptr, (frames - done) as libc::c_ulong) };
            if n == -(libc::EPIPE as libc::c_long) {
                unsafe { (self.snd_pcm_prepare)(self.pcm) };
                continue;
            }
            if n == -(libc::EINTR as libc::c_long) {
                continue;
            }
            if n < 0 {
                return Err(n as i32);
            }
            done += n as usize;
        }
        Ok(done)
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
        let scaled = (f32::from(s) * g).round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        sample.copy_from_slice(&scaled.to_le_bytes());
    }
}

/// Tracks the onboard hardware ALSA mixer level (matching `system::linux::Amixer`)
/// so volume keys and `Settings → Sound` attenuate and mute cast audio sent to the TV.
pub struct SystemVolumeTracker {
    #[cfg(target_os = "linux")]
    mixer: Option<(String, String, Option<(f32, f32)>)>,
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
        let mixer = detect_hardware_mixer();
        SystemVolumeTracker {
            #[cfg(target_os = "linux")]
            mixer,
            last_gain: 1.0,
        }
    }

    pub fn read_gain(&mut self) -> f32 {
        #[cfg(target_os = "linux")]
        if let Some((card, control, curve)) = &self.mixer {
            if let Ok(out) = Command::new("amixer").args(["-c", card, "sget", control]).output() {
                if out.status.success() {
                    let text = String::from_utf8_lossy(&out.stdout);
                    if let Some(gain) = parse_amixer_gain(&text, *curve) {
                        self.last_gain = gain;
                    }
                }
            }
        }
        self.last_gain
    }
}

/// Converts `amixer sget` output into a linear amplitude gain (`0.0..=1.0`),
/// honoring mute (`[off]`), `0%`, and perceptual 40 dB volume curves.
pub fn parse_amixer_gain(out: &str, curve: Option<(f32, f32)>) -> Option<f32> {
    if out.contains("[off]") {
        return Some(0.0);
    }
    let pct = bracket_num(out, "%]")?;
    if pct <= 0.0 {
        return Some(0.0);
    }
    if let (Some((top, span)), Some(db)) = (curve, bracket_num(out, "dB]")) {
        let level = (1.0 - (top - db) / span).clamp(0.0, 1.0);
        if level <= 0.0 {
            return Some(0.0);
        }
        // Map perceptual 0..1 level back to a 40 dB linear amplitude curve (unity at level=1.0).
        let atten_db = -span * (1.0 - level);
        return Some(10.0f32.powf(atten_db / 20.0).clamp(0.0, 1.0));
    }
    let frac = (pct / 100.0).clamp(0.0, 1.0);
    // Perceptual cubic taper when mixer has no dB metadata.
    Some((frac * frac * frac).clamp(0.0, 1.0))
}

fn bracket_num(out: &str, suffix: &str) -> Option<f32> {
    out.split('[')
        .find_map(|p| p.split_once(suffix).map(|(n, _)| n))
        .and_then(|n| n.parse().ok())
}

#[cfg(target_os = "linux")]
fn detect_hardware_mixer() -> Option<(String, String, Option<(f32, f32)>)> {
    const PREFERRED: [&str; 6] = ["Master", "Playback", "PCM", "Speaker", "Headphone", "DAC"];
    let cards = fs::read_to_string("/proc/asound/cards").ok()?;
    let card = cards
        .lines()
        .find_map(|line| {
            let first = line.split_whitespace().next()?;
            // Skip our own Loopback card (card 4) when finding the onboard codec mixer.
            if line.contains("Loopback") {
                return None;
            }
            first.bytes().all(|b| b.is_ascii_digit()).then(|| first.to_string())
        })
        .unwrap_or_else(|| "0".to_string());
    let out = Command::new("amixer").args(["-c", &card, "scontrols"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let list = String::from_utf8_lossy(&out.stdout);
    let names: Vec<String> = list.lines().filter_map(|l| l.split('\'').nth(1).map(String::from)).collect();
    let control = PREFERRED
        .iter()
        .find_map(|p| names.iter().find(|n| n.as_str() == *p))
        .or_else(|| names.first())?
        .clone();
    let curve = [format!("name={control} Playback Volume"), format!("name={control} Volume")]
        .iter()
        .find_map(|id| {
            let out = Command::new("amixer").args(["-c", &card, "cget", id]).output().ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        })
        .and_then(|s| parse_db_curve(&s));
    Some((card, control, curve))
}

#[cfg(target_os = "linux")]
fn parse_db_curve(out: &str) -> Option<(f32, f32)> {
    let field = |line: &str, key: &str| -> Option<f32> {
        let rest = &line[line.find(key)? + key.len()..];
        rest.split(|c| c == ',' || c == ' ').next()?.trim_end_matches("dB").parse().ok()
    };
    let db = out.lines().find(|l| l.contains("| dB"))?;
    let min = field(db, "-min=")?;
    let max = if db.contains("dBscale-") {
        let raw = out.lines().find(|l| l.contains("type=INTEGER"))?;
        let steps = field(raw, ",max=")? - field(raw, ",min=")?;
        min + field(db, ",step=")? * steps
    } else {
        field(db, ",max=")?
    };
    // Matches `system::linux::Curve` (10 dB headroom, 40 dB span, 12 dB minimum).
    let top = max - 10.0;
    let span = 40.0f32.min(top - min);
    (span >= 12.0).then_some((top, span))
}

#[cfg(target_os = "linux")]
impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        unsafe {
            if !self.pcm.is_null() {
                (self.snd_pcm_close)(self.pcm);
            }
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_tv_only_and_both_asound_configs() {
        let tv = asound_conf_content("MiProjA1-45791", CastAudioMode::TvOnly);
        assert!(is_cast_asound_conf(&tv));
        assert!(tv.contains("hw:Loopback,0,0"));
        assert!(tv.contains("period_size 352"));
        assert!(!tv.contains("type multi"));

        let both = asound_conf_content("客厅的小米电视 S85", CastAudioMode::Both);
        assert!(is_cast_asound_conf(&both));
        assert!(both.contains("type multi"));
        assert!(both.contains("hw:0,0"));
        assert!(both.contains("hw:Loopback,0,0"));
    }

    #[test]
    fn distinguishes_cast_and_bluetooth_asound_configs() {
        let bt = crate::bluetooth::asound_conf_content("11:22:33:44:55:66");
        assert!(!is_cast_asound_conf(&bt));
        let cast = asound_conf_content("Apple TV", CastAudioMode::TvOnly);
        assert!(is_cast_asound_conf(&cast));
    }

    #[test]
    fn scales_and_mutes_pcm_and_parses_amixer_volume() {
        let mut pcm = Vec::new();
        pcm.extend_from_slice(&10_000i16.to_le_bytes());
        pcm.extend_from_slice(&(-10_000i16).to_le_bytes());

        let mut unity = pcm.clone();
        scale_pcm_s16le(&mut unity, 1.0);
        assert_eq!(unity, pcm);

        let mut half = pcm.clone();
        scale_pcm_s16le(&mut half, 0.5);
        assert_eq!(i16::from_le_bytes([half[0], half[1]]), 5_000);
        assert_eq!(i16::from_le_bytes([half[2], half[3]]), -5_000);

        let mut muted = pcm.clone();
        scale_pcm_s16le(&mut muted, 0.0);
        assert_eq!(muted, vec![0, 0, 0, 0]);

        // Muted or 0% always yields exact 0.0 gain.
        assert_eq!(parse_amixer_gain("Mono: Playback 0 [0%] [-95.00dB] [on]", Some((-10.0, 40.0))), Some(0.0));
        assert_eq!(parse_amixer_gain("Mono: Playback 100 [50%] [-20.00dB] [off]", Some((-10.0, 40.0))), Some(0.0));
        // Full level at curve top (-10 dB on RK817) yields unity 1.0 gain.
        let full = parse_amixer_gain("Mono: Playback 200 [90%] [-10.00dB] [on]", Some((-10.0, 40.0))).unwrap();
        assert!((full - 1.0).abs() < 1e-3);
        // Midpoint (-30 dB, 20 dB below top) yields 0.1 amplitude (-20 dB).
        let mid = parse_amixer_gain("Mono: Playback 120 [60%] [-30.00dB] [on]", Some((-10.0, 40.0))).unwrap();
        assert!((mid - 0.1).abs() < 1e-2, "expected ~0.1 got {mid}");
    }
}
