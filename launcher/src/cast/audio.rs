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
#[cfg(target_os = "linux")]
const LOOPBACK_PLAYBACK_STATUS: &str = "/proc/asound/Loopback/pcm0p/sub0/status";

/// Parses Linux `/proc/asound/.../status` contents and returns whether any
/// playback client currently holds the substream open.
pub fn is_pcm_status_open(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("closed")
}

/// Returns whether any running process (e.g. a game launched during `TvOnly`
/// casting) still holds `hw:Loopback,0,0` open for playback.
pub fn loopback_playback_open() -> bool {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string(LOOPBACK_PLAYBACK_STATUS)
            .map(|s| is_pcm_status_open(&s))
            .unwrap_or(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Returns whether the rendered `/run/gizlet-asound.conf` was written by `gizlet-castd`.
pub fn is_cast_asound_conf(text: &str) -> bool {
    text.lines().any(|line| line.starts_with(CAST_ASOUND_MARKER))
}

/// Renders `/run/gizlet-asound.conf` for an active cast session.
/// - `TvOnly`: mixes all apps into `hw:Loopback,0,0` (44.1 kHz S16_LE stereo).
/// - `Both`: duplicates output to both onboard `card0` and `Loopback,0,0`. The
///   onboard half is the onboard route's own `dmix`
///   ([`crate::audio_route::onboard_dmix`]), so programs still playing on it
///   share the speaker with the cast.
pub fn asound_conf_content(device_name: &str, mode: CastAudioMode) -> String {
    asound_conf_content_with_mic(device_name, mode, None)
}

/// Renders `/run/gizlet-asound.conf` for an active cast session, combining
/// `capture.pcm "plughw:Loopback,1,<substream>"` via `type asym` when an ATVV
/// wireless microphone is connected.
pub fn asound_conf_content_with_mic(
    device_name: &str,
    mode: CastAudioMode,
    mic_substream: Option<u8>,
) -> String {
    asound_conf_content_with_mic_on_card(device_name, mode, mic_substream, 0)
}

/// Renders `/run/gizlet-asound.conf` for an active cast session, targeting
/// `onboard_card` for `CastAudioMode::Both`.
pub fn asound_conf_content_with_mic_on_card(
    device_name: &str,
    mode: CastAudioMode,
    mic_substream: Option<u8>,
    onboard_card: u32,
) -> String {
    let clean: String = device_name.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    let (header, prefix, target_pcm) = match mode {
        CastAudioMode::TvOnly => (
            format!("{CAST_ASOUND_MARKER} sound goes to {clean}.\n"),
            format!(
                "pcm.gizlet_cast_in {{\n\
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
                 }}\n"
            ),
            "gizlet_cast_in",
        ),
        CastAudioMode::Both => (
            format!("{CAST_ASOUND_MARKER} sound goes to {clean} and handheld.\n"),
            format!(
                "pcm.gizlet_cast_loop {{\n\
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
                 {local}\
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
                 }}\n",
                local = crate::audio_route::onboard_dmix_for("gizlet_cast_local", onboard_card)
            ),
            "gizlet_cast_route",
        ),
    };
    let tail = match mic_substream {
        Some(sub) => format!(
            "pcm.gizlet_cast_play {{\n\
                 type plug\n\
                 slave.pcm \"{target_pcm}\"\n\
             }}\n\
             pcm.!default {{\n\
                 type asym\n\
                 playback.pcm \"gizlet_cast_play\"\n\
                 capture.pcm \"plughw:Loopback,1,{sub}\"\n\
             }}\n"
        ),
        None => format!(
            "pcm.!default {{\n\
                 type plug\n\
                 slave.pcm \"{target_pcm}\"\n\
             }}\n"
        ),
    };
    format!("{header}{prefix}{tail}")
}

/// Parses an existing cast `/run/gizlet-asound.conf` header and updates it with
/// the latest ATVV microphone substream (if any).
pub fn refresh_cast_route_mic_at(path: &Path, mic_substream: Option<u8>) -> io::Result<()> {
    let Ok(existing) = fs::read_to_string(path) else {
        return Ok(());
    };
    let Some(first) = existing.lines().next() else {
        return Ok(());
    };
    let Some(rest) = first.strip_prefix(CAST_ASOUND_MARKER) else {
        return Ok(());
    };
    let rest = rest.trim_start();
    let Some(body) = rest.strip_prefix("sound goes to ") else {
        return Ok(());
    };
    let (device_name, mode) = if let Some(name) = body.strip_suffix(" and handheld.") {
        (name, CastAudioMode::Both)
    } else if let Some(name) = body.strip_suffix('.') {
        (name, CastAudioMode::TvOnly)
    } else {
        return Ok(());
    };
    let content = asound_conf_content_with_mic_on_card(
        device_name,
        mode,
        mic_substream,
        crate::usb_audio::onboard_card(),
    );
    // Read by every app's ALSA, whatever user it runs as.
    crate::write_readable(path, content.as_bytes())
}

/// Ensures `snd-aloop` is loaded on demand and returns true when the ALSA
/// Loopback card is available.
pub fn ensure_loopback_available() -> bool {
    if Path::new(LOOPBACK_CARD_PROC).exists() {
        return true;
    }
    let _ = Command::new("modprobe")
        .args(["snd-aloop", "index=4", "pcm_substreams=2"])
        .status();
    if !Path::new(LOOPBACK_CARD_PROC).exists() {
        let _ = Command::new("modprobe").arg("snd-aloop").status();
    }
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
    let mic_sub = crate::bluetooth::active_atvv_mic_route().map(|m| m.substream);
    apply_route_with_mic_at(path, device_name, mode, mic_sub)
}

pub fn apply_route_with_mic_at(
    path: &Path,
    device_name: &str,
    mode: CastAudioMode,
    mic_substream: Option<u8>,
) -> io::Result<()> {
    let content = asound_conf_content_with_mic_on_card(
        device_name,
        mode,
        mic_substream,
        crate::usb_audio::onboard_card(),
    );
    // Read by every app's ALSA, whatever user it runs as.
    crate::write_readable(path, content.as_bytes())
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
    snd_pcm_wait: unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int,
    snd_pcm_prepare: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    snd_pcm_resume: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    snd_pcm_close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
}

#[cfg(target_os = "linux")]
unsafe impl Send for LoopbackCapture {}

#[cfg(target_os = "linux")]
unsafe fn load_alsa_sym<T>(lib: *mut libc::c_void, name: &str) -> Result<T, String> {
    use std::ffi::CString;
    let c = CString::new(name).unwrap();
    let ptr = libc::dlsym(lib, c.as_ptr());
    if ptr.is_null() {
        return Err(format!("missing symbol {name} in libasound.so.2"));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

#[cfg(target_os = "linux")]
impl LoopbackCapture {
    pub fn open() -> Result<Self, String> {
        use std::ffi::CString;

        let lib_name = CString::new("libasound.so.2").unwrap();
        let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("cannot load libasound.so.2".into());
        }

        type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, *const libc::c_char, libc::c_int, libc::c_int) -> libc::c_int;
        type SetParamsFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int, libc::c_int, libc::c_uint, libc::c_uint, libc::c_int, libc::c_uint) -> libc::c_int;
        type ReadiFn = unsafe extern "C" fn(*mut libc::c_void, *mut libc::c_void, libc::c_ulong) -> libc::c_long;
        type WaitFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int;
        type PrepareFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type ResumeFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;

        let loaded = unsafe {
            (|| -> Result<_, String> {
                Ok((
                    load_alsa_sym::<OpenFn>(lib, "snd_pcm_open")?,
                    load_alsa_sym::<SetParamsFn>(lib, "snd_pcm_set_params")?,
                    load_alsa_sym::<ReadiFn>(lib, "snd_pcm_readi")?,
                    load_alsa_sym::<WaitFn>(lib, "snd_pcm_wait")?,
                    load_alsa_sym::<PrepareFn>(lib, "snd_pcm_prepare")?,
                    load_alsa_sym::<ResumeFn>(lib, "snd_pcm_resume")?,
                    load_alsa_sym::<CloseFn>(lib, "snd_pcm_close")?,
                ))
            })()
        };
        let (snd_pcm_open, snd_pcm_set_params, snd_pcm_readi, snd_pcm_wait, snd_pcm_prepare, snd_pcm_resume, snd_pcm_close) = match loaded {
            Ok(syms) => syms,
            Err(e) => {
                unsafe { libc::dlclose(lib) };
                return Err(e);
            }
        };

        let dev = CString::new("hw:Loopback,1,0").unwrap();
        let mut pcm: *mut libc::c_void = std::ptr::null_mut();
        // SND_PCM_STREAM_CAPTURE = 1, SND_PCM_NONBLOCK = 1 so stop signals wake within <= 40 ms.
        let rc = unsafe { snd_pcm_open(&mut pcm, dev.as_ptr(), 1, 1) };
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
            snd_pcm_wait,
            snd_pcm_prepare,
            snd_pcm_resume,
            snd_pcm_close,
        })
    }

    /// Reads up to `frames` stereo S16LE frames into `buf` (`buf.len() >= frames * 4`),
    /// waking within ~40 ms whenever `stop` is raised.
    pub fn read_frames(&mut self, buf: &mut [u8], frames: usize, stop: &std::sync::atomic::AtomicBool) -> Result<usize, i32> {
        use std::sync::atomic::Ordering;

        let mut done = 0usize;
        while done < frames && !stop.load(Ordering::Relaxed) {
            let ptr = unsafe { buf.as_mut_ptr().add(done * 4) } as *mut libc::c_void;
            let n = unsafe { (self.snd_pcm_readi)(self.pcm, ptr, (frames - done) as libc::c_ulong) };
            if n == -(libc::EAGAIN as libc::c_long) {
                let w = unsafe { (self.snd_pcm_wait)(self.pcm, 40) };
                if w == -(libc::EPIPE as libc::c_int) {
                    unsafe { (self.snd_pcm_prepare)(self.pcm) };
                } else if w == -(libc::ESTRPIPE as libc::c_int) {
                    let r = unsafe { (self.snd_pcm_resume)(self.pcm) };
                    if r < 0 && r != -(libc::EAGAIN as libc::c_int) {
                        unsafe { (self.snd_pcm_prepare)(self.pcm) };
                    }
                }
                if w == 0 && done == 0 {
                    return Ok(0);
                }
                continue;
            }
            if n == -(libc::EPIPE as libc::c_long) {
                unsafe { (self.snd_pcm_prepare)(self.pcm) };
                continue;
            }
            if n == -(libc::ESTRPIPE as libc::c_long) {
                let r = unsafe { (self.snd_pcm_resume)(self.pcm) };
                if r < 0 && r != -(libc::EAGAIN as libc::c_int) {
                    unsafe { (self.snd_pcm_prepare)(self.pcm) };
                }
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

/// Linux ALSA local playback handle used by the post-cast fallback bridge so
/// games that opened `hw:Loopback,0,0` during `TvOnly` casting keep playing on
/// the handheld speaker (or restored Bluetooth speaker) after casting stops.
#[cfg(target_os = "linux")]
struct LocalPlayback {
    lib: *mut libc::c_void,
    pcm: *mut libc::c_void,
    snd_pcm_writei: unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void, libc::c_ulong) -> libc::c_long,
    snd_pcm_wait: unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int,
    snd_pcm_prepare: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    snd_pcm_resume: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    snd_pcm_close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
}

#[cfg(target_os = "linux")]
impl LocalPlayback {
    fn open() -> Result<Self, String> {
        use std::ffi::CString;

        let lib_name = CString::new("libasound.so.2").unwrap();
        let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err("cannot load libasound.so.2".into());
        }

        type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, *const libc::c_char, libc::c_int, libc::c_int) -> libc::c_int;
        type SetParamsFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int, libc::c_int, libc::c_uint, libc::c_uint, libc::c_int, libc::c_uint) -> libc::c_int;
        type WriteiFn = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void, libc::c_ulong) -> libc::c_long;
        type WaitFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int) -> libc::c_int;
        type PrepareFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type ResumeFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type FreeCfgFn = unsafe extern "C" fn() -> libc::c_int;

        let loaded = unsafe {
            (|| -> Result<_, String> {
                Ok((
                    load_alsa_sym::<OpenFn>(lib, "snd_pcm_open")?,
                    load_alsa_sym::<SetParamsFn>(lib, "snd_pcm_set_params")?,
                    load_alsa_sym::<WriteiFn>(lib, "snd_pcm_writei")?,
                    load_alsa_sym::<WaitFn>(lib, "snd_pcm_wait")?,
                    load_alsa_sym::<PrepareFn>(lib, "snd_pcm_prepare")?,
                    load_alsa_sym::<ResumeFn>(lib, "snd_pcm_resume")?,
                    load_alsa_sym::<CloseFn>(lib, "snd_pcm_close")?,
                    load_alsa_sym::<FreeCfgFn>(lib, "snd_config_update_free_global").ok(),
                ))
            })()
        };
        let (snd_pcm_open, snd_pcm_set_params, snd_pcm_writei, snd_pcm_wait, snd_pcm_prepare, snd_pcm_resume, snd_pcm_close, free_cfg) = match loaded {
            Ok(syms) => syms,
            Err(e) => {
                unsafe { libc::dlclose(lib) };
                return Err(e);
            }
        };

        // Force libasound to re-read `/run/gizlet-asound.conf` after `restore_route()`.
        if let Some(f) = free_cfg {
            unsafe { f() };
        }

        // Guard against any audio feedback loop: never open `"default"` if
        // `/run/gizlet-asound.conf` still targets `gizlet-castd` / Loopback.
        let asound_is_cast = fs::read_to_string(ASOUND_CONF)
            .map(|s| is_cast_asound_conf(&s))
            .unwrap_or(false);
        let fallback_hw = format!("plughw:{},0", crate::usb_audio::onboard_card());
        let candidates: Vec<&str> = if asound_is_cast {
            vec![fallback_hw.as_str()]
        } else {
            vec!["default", fallback_hw.as_str()]
        };

        let mut pcm: *mut libc::c_void = std::ptr::null_mut();
        for name in &candidates {
            let dev = CString::new(*name).unwrap();
            // SND_PCM_STREAM_PLAYBACK = 0, SND_PCM_NONBLOCK = 1
            let rc = unsafe { snd_pcm_open(&mut pcm, dev.as_ptr(), 0, 1) };
            if rc >= 0 && !pcm.is_null() {
                let prc = unsafe { snd_pcm_set_params(pcm, 2, 3, 2, 44_100, 1, 64_000) };
                if prc >= 0 {
                    return Ok(LocalPlayback {
                        lib,
                        pcm,
                        snd_pcm_writei,
                        snd_pcm_wait,
                        snd_pcm_prepare,
                        snd_pcm_resume,
                        snd_pcm_close,
                    });
                }
                unsafe { snd_pcm_close(pcm) };
                pcm = std::ptr::null_mut();
            }
        }
        unsafe { libc::dlclose(lib) };
        Err("cannot open local playback PCM".into())
    }

    fn write_frames(&mut self, buf: &[u8], frames: usize, stop: &std::sync::atomic::AtomicBool) -> Result<usize, i32> {
        use std::sync::atomic::Ordering;

        let mut done = 0usize;
        while done < frames && !stop.load(Ordering::Relaxed) {
            let ptr = unsafe { buf.as_ptr().add(done * 4) } as *const libc::c_void;
            let n = unsafe { (self.snd_pcm_writei)(self.pcm, ptr, (frames - done) as libc::c_ulong) };
            if n == -(libc::EAGAIN as libc::c_long) {
                let w = unsafe { (self.snd_pcm_wait)(self.pcm, 40) };
                if w == -(libc::EPIPE as libc::c_int) {
                    unsafe { (self.snd_pcm_prepare)(self.pcm) };
                } else if w == -(libc::ESTRPIPE as libc::c_int) {
                    let r = unsafe { (self.snd_pcm_resume)(self.pcm) };
                    if r < 0 && r != -(libc::EAGAIN as libc::c_int) {
                        unsafe { (self.snd_pcm_prepare)(self.pcm) };
                    }
                }
                continue;
            }
            if n == -(libc::EPIPE as libc::c_long) {
                unsafe { (self.snd_pcm_prepare)(self.pcm) };
                continue;
            }
            if n == -(libc::ESTRPIPE as libc::c_long) {
                let r = unsafe { (self.snd_pcm_resume)(self.pcm) };
                if r < 0 && r != -(libc::EAGAIN as libc::c_int) {
                    unsafe { (self.snd_pcm_prepare)(self.pcm) };
                }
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

#[cfg(target_os = "linux")]
impl Drop for LocalPlayback {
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

/// Bridges `hw:Loopback,1,0` to the active local ALSA output (`default` or
/// `plughw:0,0`) until either `stop` is raised or every playback client has
/// closed `hw:Loopback,0,0`.
#[cfg(target_os = "linux")]
pub fn run_local_loopback_bridge(stop: &std::sync::atomic::AtomicBool) {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let Ok(mut cap) = LoopbackCapture::open() else {
        eprintln!("gizlet-castd: fallback bridge could not open hw:Loopback,1,0");
        return;
    };
    let mut playback: Option<LocalPlayback> = None;
    let mut last_asound: Option<String> = fs::read_to_string(ASOUND_CONF).ok();
    let mut last_check = Instant::now();
    let mut pcm = [0u8; crate::cast::alac::PCM_BYTES_PER_PACKET];

    while !stop.load(Ordering::Relaxed) {
        if last_check.elapsed() >= Duration::from_millis(200) {
            last_check = Instant::now();
            if !loopback_playback_open() {
                break;
            }
            let cur_asound = fs::read_to_string(ASOUND_CONF).ok();
            if cur_asound.as_deref().is_some_and(is_cast_asound_conf) {
                break;
            }
            if cur_asound != last_asound {
                last_asound = cur_asound;
                playback = None;
            }
        }

        match cap.read_frames(&mut pcm, crate::cast::alac::FRAMES_PER_PACKET, stop) {
            Ok(0) => {
                if !loopback_playback_open() {
                    break;
                }
            }
            Ok(n) => {
                if playback.is_none() {
                    match LocalPlayback::open() {
                        Ok(p) => playback = Some(p),
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                    }
                }
                if let Some(pb) = playback.as_mut() {
                    if pb.write_frames(&pcm[..n * 4], n, stop).is_err() {
                        playback = None;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                if !loopback_playback_open() {
                    break;
                }
            }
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

    #[test]
    fn parses_loopback_pcm_status_open_vs_closed() {
        assert!(!is_pcm_status_open("closed\n"));
        assert!(!is_pcm_status_open("CLOSED"));
        assert!(!is_pcm_status_open("  \n"));
        assert!(is_pcm_status_open("state: RUNNING\nowner_pid   : 1234\n"));
        assert!(is_pcm_status_open("state: PREPARED\n"));
        assert!(is_pcm_status_open("state: SUSPENDED\n"));
    }

    #[test]
    fn merges_atvv_mic_into_cast_asound_conf() {
        let dir = std::env::temp_dir().join(format!("gizlet-cast-mic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("gizlet-asound.conf");

        apply_route_with_mic_at(&conf, "客厅电视", CastAudioMode::TvOnly, Some(1)).unwrap();
        let text = fs::read_to_string(&conf).unwrap();
        assert!(is_cast_asound_conf(&text));
        assert!(text.contains("type asym"));
        assert!(text.contains("playback.pcm \"gizlet_cast_play\""));
        assert!(text.contains("capture.pcm \"plughw:Loopback,1,1\""));

        // Removing mic restores plain plug playback while preserving Cast mode & name.
        refresh_cast_route_mic_at(&conf, None).unwrap();
        let restored = fs::read_to_string(&conf).unwrap();
        assert!(!restored.contains("type asym"));
        assert!(restored.contains("sound goes to 客厅电视."));

        // Enabling mic on Both mode preserves Both routing + adds substream 1 capture.
        apply_route_with_mic_at(&conf, "客厅电视", CastAudioMode::Both, None).unwrap();
        refresh_cast_route_mic_at(&conf, Some(1)).unwrap();
        let both_mic = fs::read_to_string(&conf).unwrap();
        assert!(both_mic.contains("sound goes to 客厅电视 and handheld."));
        assert!(both_mic.contains("type asym"));
        assert!(both_mic.contains("gizlet_cast_route"));
        assert!(both_mic.contains("plughw:Loopback,1,1"));

        let _ = fs::remove_dir_all(&dir);
    }
}
