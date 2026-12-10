//! `snd-aloop` virtual microphone writer (`16000 Hz`, `S16_LE`, mono).
//!
//! Uses `hw:Loopback,0,1` when `pcm_substreams >= 2` so Cast audio stays
//! isolated on substream 0 (`44100 Hz` stereo), and disables the virtual ALSA
//! mic route cleanly if a separate substream is unavailable rather than
//! claiming Cast's substream 0. While active, feeds real-time 16 ms frames or
//! digital zero silence when idle so ALSA capture clients never block on XRUNs.

use crate::bluetooth::{self, AtvvMicRoute, BT_MIC_ROUTE_PATH};
use std::collections::VecDeque;
#[cfg(target_os = "linux")]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
#[cfg(target_os = "linux")]
use std::time::Instant;
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u32 = 1;
pub const FRAME_SAMPLES: usize = 256; // 16 ms @ 16 kHz
pub const TAIL_SILENCE_SAMPLES: usize = (SAMPLE_RATE as usize * 80) / 1000; // 80 ms = 1280 samples

const LOOPBACK_PROC: &str = "/proc/asound/Loopback";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopbackSelection {
    pub substream: u8,
}

impl LoopbackSelection {
    pub fn playback_device(self) -> String {
        format!("hw:Loopback,0,{}", self.substream)
    }

    pub fn capture_device(self) -> String {
        format!("plughw:Loopback,1,{}", self.substream)
    }
}

/// Clears any stale `/run/gizlet/bt-mic.json` left behind by an unclean exit
/// before restoring `/run/gizlet-asound.conf` at daemon startup.
pub fn clear_stale_mic_route(device_dir: &Path) {
    if clear_stale_mic_route_at(Path::new(BT_MIC_ROUTE_PATH)) {
        let _ = bluetooth::sync_audio_output_prefer(device_dir, None);
    }
}

pub fn clear_stale_mic_route_at(route_path: &Path) -> bool {
    let had_route = bluetooth::read_atvv_mic_route_at(route_path).is_some() || route_path.exists();
    if had_route {
        let _ = bluetooth::write_atvv_mic_route_at(route_path, None);
    }
    had_route
}

pub fn select_loopback_substream_with(sub1_exists: bool) -> Option<LoopbackSelection> {
    sub1_exists.then_some(LoopbackSelection { substream: 1 })
}

pub fn ensure_loopback_substream() -> Option<LoopbackSelection> {
    if !Path::new(LOOPBACK_PROC).exists() {
        let _ = Command::new("modprobe")
            .args(["snd-aloop", "index=4", "pcm_substreams=2"])
            .status();
        if !Path::new(LOOPBACK_PROC).exists() {
            let _ = Command::new("modprobe").arg("snd-aloop").status();
        }
    }
    if !Path::new(LOOPBACK_PROC).exists() {
        return None;
    }
    let sub1_exists = Path::new("/proc/asound/Loopback/pcm0p/sub1").exists();
    select_loopback_substream_with(sub1_exists)
}

/// Thread-safe FIFO sample queue feeding the loopback ALSA thread.
#[derive(Default)]
pub struct PcmQueue {
    samples: VecDeque<i16>,
    active_tail_pending: bool,
}

impl PcmQueue {
    pub fn push_speech(&mut self, pcm: &[i16]) {
        if self.samples.len() > SAMPLE_RATE as usize * 2 {
            // Keep max 2s queued so latency stays tight.
            let drop_n = self.samples.len() - SAMPLE_RATE as usize;
            self.samples.drain(..drop_n);
        }
        self.samples.extend(pcm);
        self.active_tail_pending = true;
    }

    pub fn push_tail_silence(&mut self) {
        if self.active_tail_pending {
            self.samples
                .extend(std::iter::repeat_n(0i16, TAIL_SILENCE_SAMPLES));
            self.active_tail_pending = false;
        }
    }

    pub fn next_frame(&mut self, out: &mut [i16; FRAME_SAMPLES]) -> bool {
        if self.samples.is_empty() {
            out.fill(0);
            return false;
        }
        for slot in out.iter_mut() {
            *slot = self.samples.pop_front().unwrap_or(0);
        }
        true
    }
}

enum Ctrl {
    Stop,
}

pub struct AloopWriter {
    pub substream: u8,
    pub(crate) queue: Arc<Mutex<PcmQueue>>,
    ctrl_tx: mpsc::Sender<Ctrl>,
    join: Option<JoinHandle<()>>,
    device_dir: PathBuf,
    route_path: Option<PathBuf>,
}

impl AloopWriter {
    pub fn start(mac: &str, name: &str, device_dir: PathBuf) -> Option<Self> {
        let sel = ensure_loopback_substream()?;
        let route_path = PathBuf::from(BT_MIC_ROUTE_PATH);
        let route = AtvvMicRoute {
            mac: mac.to_string(),
            name: name.to_string(),
            substream: sel.substream,
        };
        let _ = bluetooth::write_atvv_mic_route_at(&route_path, Some(&route));
        let _ = bluetooth::sync_audio_output_prefer(&device_dir, None);

        let queue = Arc::new(Mutex::new(PcmQueue::default()));
        let (ctrl_tx, ctrl_rx) = mpsc::channel();
        let q = Arc::clone(&queue);
        let dev_name = sel.playback_device();
        let join = thread::Builder::new()
            .name("gizlet-bt-mic-pcm".into())
            .spawn(move || run_writer_loop(&dev_name, q, ctrl_rx))
            .ok();

        Some(Self {
            substream: sel.substream,
            queue,
            ctrl_tx,
            join,
            device_dir,
            route_path: Some(route_path),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(substream: u8, queue: Arc<Mutex<PcmQueue>>) -> Self {
        let (ctrl_tx, _ctrl_rx) = mpsc::channel();
        Self {
            substream,
            queue,
            ctrl_tx,
            join: None,
            device_dir: PathBuf::new(),
            route_path: None,
        }
    }

    pub fn update_active_device(&self, mac: &str, name: &str) {
        let Some(ref route_path) = self.route_path else {
            return;
        };
        let route = AtvvMicRoute {
            mac: mac.to_string(),
            name: name.to_string(),
            substream: self.substream,
        };
        let _ = bluetooth::write_atvv_mic_route_at(route_path, Some(&route));
    }

    pub fn push_pcm(&self, samples: &[i16]) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_speech(samples);
        }
    }

    pub fn finish_utterance(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_tail_silence();
        }
    }
}

impl Drop for AloopWriter {
    fn drop(&mut self) {
        let _ = self.ctrl_tx.send(Ctrl::Stop);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        if let Some(ref route_path) = self.route_path {
            let _ = bluetooth::write_atvv_mic_route_at(route_path, None);
            let _ = bluetooth::sync_audio_output_prefer(&self.device_dir, None);
        }
    }
}

#[cfg(target_os = "linux")]
fn run_writer_loop(device: &str, queue: Arc<Mutex<PcmQueue>>, ctrl_rx: mpsc::Receiver<Ctrl>) {
    use std::ffi::CString;

    let mut alsa = match AlsaPlayback::open(device) {
        Ok(p) => Some(p),
        Err(err) => {
            eprintln!("gizlet-bt-remote: unable to open {device}: {err}");
            None
        }
    };

    let frame_dur = Duration::from_millis(16);
    let mut next_tick = Instant::now();
    let mut frame = [0i16; FRAME_SAMPLES];
    let mut last_reopen = Instant::now() - Duration::from_secs(10);

    loop {
        if ctrl_rx.try_recv().is_ok() {
            break;
        }
        if alsa.is_none() && last_reopen.elapsed() >= Duration::from_secs(2) {
            last_reopen = Instant::now();
            alsa = AlsaPlayback::open(device).ok();
        }

        let had_speech = queue
            .lock()
            .map(|mut q| q.next_frame(&mut frame))
            .unwrap_or(false);

        if let Some(ref mut pcm) = alsa {
            // Write silence only when capture stream is open or right after speech to prevent busy spinning;
            // keeping continuous write when capture is active keeps timing exact without dropping samples.
            if had_speech || loopback_capture_open_for(device) {
                if let Err(err) = pcm.write_frame(&frame) {
                    eprintln!("gizlet-bt-remote: loopback write error: {err}");
                    alsa = None;
                }
            }
        }

        next_tick += frame_dur;
        let now = Instant::now();
        if next_tick > now {
            thread::sleep(next_tick - now);
        } else if now.duration_since(next_tick) > Duration::from_millis(200) {
            next_tick = now;
        }
    }
    let _ = CString::new(device); // keep unused CString import check clean
}

#[cfg(not(target_os = "linux"))]
fn run_writer_loop(_device: &str, queue: Arc<Mutex<PcmQueue>>, ctrl_rx: mpsc::Receiver<Ctrl>) {
    let mut frame = [0i16; FRAME_SAMPLES];
    while ctrl_rx.try_recv().is_err() {
        if let Ok(mut q) = queue.lock() {
            q.next_frame(&mut frame);
        }
        thread::sleep(Duration::from_millis(16));
    }
}

#[cfg(target_os = "linux")]
fn loopback_capture_open_for(playback_dev: &str) -> bool {
    let sub = playback_dev.rsplit(',').next().unwrap_or("1");
    let path = format!("/proc/asound/Loopback/pcm1c/sub{sub}/status");
    fs::read_to_string(path)
        .map(|s| crate::cast::audio::is_pcm_status_open(&s))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
struct AlsaPlayback {
    lib: *mut libc::c_void,
    pcm: *mut libc::c_void,
    snd_pcm_writei: unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void, libc::c_ulong) -> libc::c_long,
    snd_pcm_prepare: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    snd_pcm_resume: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
    snd_pcm_close: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
}

#[cfg(target_os = "linux")]
unsafe impl Send for AlsaPlayback {}

#[cfg(target_os = "linux")]
unsafe fn load_sym<T>(lib: *mut libc::c_void, name: &str) -> Result<T, String> {
    use std::ffi::CString;
    let c = CString::new(name).unwrap();
    let ptr = libc::dlsym(lib, c.as_ptr());
    if ptr.is_null() {
        return Err(format!("missing symbol {name}"));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

#[cfg(target_os = "linux")]
impl AlsaPlayback {
    fn open(device: &str) -> Result<Self, String> {
        use std::ffi::CString;

        let mut lib = std::ptr::null_mut();
        for cand in [
            "libasound.so.2",
            "/usr/lib/aarch64-linux-gnu/libasound.so.2",
            "/lib/aarch64-linux-gnu/libasound.so.2",
        ] {
            let c = CString::new(cand).unwrap();
            lib = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !lib.is_null() {
                break;
            }
        }
        if lib.is_null() {
            return Err("cannot load libasound.so.2".into());
        }

        type OpenFn = unsafe extern "C" fn(*mut *mut libc::c_void, *const libc::c_char, libc::c_int, libc::c_int) -> libc::c_int;
        type SetParamsFn = unsafe extern "C" fn(*mut libc::c_void, libc::c_int, libc::c_int, libc::c_uint, libc::c_uint, libc::c_int, libc::c_uint) -> libc::c_int;
        type WriteiFn = unsafe extern "C" fn(*mut libc::c_void, *const libc::c_void, libc::c_ulong) -> libc::c_long;
        type PrepareFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type ResumeFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;
        type CloseFn = unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int;

        let syms = unsafe {
            (|| -> Result<_, String> {
                Ok((
                    load_sym::<OpenFn>(lib, "snd_pcm_open")?,
                    load_sym::<SetParamsFn>(lib, "snd_pcm_set_params")?,
                    load_sym::<WriteiFn>(lib, "snd_pcm_writei")?,
                    load_sym::<PrepareFn>(lib, "snd_pcm_prepare")?,
                    load_sym::<ResumeFn>(lib, "snd_pcm_resume")?,
                    load_sym::<CloseFn>(lib, "snd_pcm_close")?,
                ))
            })()
        };
        let (snd_pcm_open, snd_pcm_set_params, snd_pcm_writei, snd_pcm_prepare, snd_pcm_resume, snd_pcm_close) =
            match syms {
                Ok(s) => s,
                Err(e) => {
                    unsafe { libc::dlclose(lib) };
                    return Err(e);
                }
            };

        let c_dev = CString::new(device).unwrap();
        let mut pcm: *mut libc::c_void = std::ptr::null_mut();
        // SND_PCM_STREAM_PLAYBACK = 0, mode = 0 (blocking with 64 ms latency target)
        let rc = unsafe { snd_pcm_open(&mut pcm, c_dev.as_ptr(), 0, 0) };
        if rc < 0 || pcm.is_null() {
            unsafe { libc::dlclose(lib) };
            return Err(format!("snd_pcm_open({device}) failed ({rc})"));
        }

        // SND_PCM_FORMAT_S16_LE = 2, SND_PCM_ACCESS_RW_INTERLEAVED = 3, 1 ch, 16000 Hz
        let rc = unsafe { snd_pcm_set_params(pcm, 2, 3, CHANNELS, SAMPLE_RATE, 1, 64_000) };
        if rc < 0 {
            unsafe {
                snd_pcm_close(pcm);
                libc::dlclose(lib);
            }
            return Err(format!("snd_pcm_set_params failed ({rc})"));
        }

        Ok(Self {
            lib,
            pcm,
            snd_pcm_writei,
            snd_pcm_prepare,
            snd_pcm_resume,
            snd_pcm_close,
        })
    }

    fn write_frame(&mut self, samples: &[i16; FRAME_SAMPLES]) -> Result<(), String> {
        let mut offset = 0usize;
        while offset < samples.len() {
            let n = unsafe {
                (self.snd_pcm_writei)(
                    self.pcm,
                    samples[offset..].as_ptr().cast(),
                    (samples.len() - offset) as libc::c_ulong,
                )
            };
            if n == -(libc::EAGAIN as libc::c_long) {
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            if n == -(libc::EPIPE as libc::c_long) {
                unsafe { (self.snd_pcm_prepare)(self.pcm) };
                continue;
            }
            if n == -(libc::ESTRPIPE as libc::c_long) {
                unsafe {
                    let rc = (self.snd_pcm_resume)(self.pcm);
                    if rc < 0 {
                        (self.snd_pcm_prepare)(self.pcm);
                    }
                }
                continue;
            }
            if n < 0 {
                return Err(format!("snd_pcm_writei={n}"));
            }
            offset += n as usize;
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for AlsaPlayback {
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
    fn requires_dedicated_substream_1_and_never_claims_cast_substream_0() {
        assert_eq!(
            select_loopback_substream_with(true),
            Some(LoopbackSelection { substream: 1 })
        );
        assert_eq!(select_loopback_substream_with(false), None);
        assert_eq!(LoopbackSelection { substream: 1 }.capture_device(), "plughw:Loopback,1,1");
    }

    #[test]
    fn clear_stale_mic_route_removes_leftover_route_file() {
        let dir = std::env::temp_dir().join(format!("gizlet-aloop-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let route_path = dir.join("bt-mic.json");
        assert!(!clear_stale_mic_route_at(&route_path));

        let stale = AtvvMicRoute {
            mac: "66:77:88:99:AA:BB".into(),
            name: "Stale Remote".into(),
            substream: 1,
        };
        bluetooth::write_atvv_mic_route_at(&route_path, Some(&stale)).unwrap();
        assert!(route_path.exists());
        assert!(clear_stale_mic_route_at(&route_path));
        assert!(!route_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pcm_queue_appends_80ms_zero_tail_after_speech() {
        let mut q = PcmQueue::default();
        let speech = vec![1234i16; FRAME_SAMPLES];
        q.push_speech(&speech);
        q.push_tail_silence();

        let mut frame = [0i16; FRAME_SAMPLES];
        assert!(q.next_frame(&mut frame));
        assert_eq!(frame, [1234i16; FRAME_SAMPLES]);

        // 80 ms = 1280 samples = 5 frames of digital zero tail
        for _ in 0..5 {
            assert!(q.next_frame(&mut frame));
            assert_eq!(frame, [0i16; FRAME_SAMPLES]);
        }
        assert!(!q.next_frame(&mut frame));
    }
}
