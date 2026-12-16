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
use std::time::{Duration, Instant};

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
        let mut cmd = Command::new("modprobe");
        cmd.args(["snd-aloop", "index=4", "pcm_substreams=2"]);
        let _ = crate::process::isolate_child(&mut cmd).status();
        if !Path::new(LOOPBACK_PROC).exists() {
            let mut fallback = Command::new("modprobe");
            fallback.arg("snd-aloop");
            let _ = crate::process::isolate_child(&mut fallback).status();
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

trait PlaybackSink: Send + 'static {
    fn write_frame(&mut self, frame: &[i16; FRAME_SAMPLES]) -> Result<(), String>;
    fn capture_open(&self) -> bool;
    fn reopen(&mut self) -> Result<(), String> {
        Ok(())
    }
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
        let dev_name = sel.playback_device();
        #[cfg(target_os = "linux")]
        {
            Self::start_with(
                mac,
                name,
                sel.substream,
                device_dir,
                Some(PathBuf::from(BT_MIC_ROUTE_PATH)),
                move || LinuxAlsaSink::open(dev_name),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = dev_name;
            Self::start_with(
                mac,
                name,
                sel.substream,
                device_dir,
                Some(PathBuf::from(BT_MIC_ROUTE_PATH)),
                || Ok(NullSink),
            )
        }
    }

    fn start_with<S, F>(
        mac: &str,
        name: &str,
        substream: u8,
        device_dir: PathBuf,
        route_path: Option<PathBuf>,
        open_initial: F,
    ) -> Option<Self>
    where
        S: PlaybackSink,
        F: FnOnce() -> Result<S, String> + Send + 'static,
    {
        let queue = Arc::new(Mutex::new(PcmQueue::default()));
        let (ctrl_tx, ctrl_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let q = Arc::clone(&queue);
        let dev_name = LoopbackSelection { substream }.playback_device();
        let join = thread::Builder::new()
            .name("gizlet-bt-mic-pcm".into())
            .spawn(move || run_writer_loop_with(&dev_name, q, ctrl_rx, ready_tx, open_initial))
            .ok()?;

        // Configure 16 kHz loopback playback BEFORE advertising bt-mic.json so no
        // capture client can lock snd-aloop at a conflicting rate first.
        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                eprintln!("gizlet-bt-remote: loopback writer startup failed: {err}");
                let _ = join.join();
                return None;
            }
            Err(_) => {
                let _ = join.join();
                return None;
            }
        }

        if let Some(ref rp) = route_path {
            let route = AtvvMicRoute {
                mac: mac.to_string(),
                name: name.to_string(),
                substream,
            };
            let _ = bluetooth::write_atvv_mic_route_at(rp, Some(&route));
            let _ = bluetooth::sync_audio_output_prefer(&device_dir, None);
        }

        Some(Self {
            substream,
            queue,
            ctrl_tx,
            join: Some(join),
            device_dir,
            route_path,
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

fn run_writer_loop_with<S, F>(
    device: &str,
    queue: Arc<Mutex<PcmQueue>>,
    ctrl_rx: mpsc::Receiver<Ctrl>,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
    open_initial: F,
) where
    S: PlaybackSink,
    F: FnOnce() -> Result<S, String>,
{
    let mut sink = match open_initial() {
        Ok(s) => {
            let _ = ready_tx.send(Ok(()));
            s
        }
        Err(err) => {
            eprintln!("gizlet-bt-remote: unable to open {device}: {err}");
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let mut ready = true;

    let frame_dur = Duration::from_millis(16);
    let mut next_tick = Instant::now();
    let mut frame = [0i16; FRAME_SAMPLES];
    let mut last_reopen = Instant::now() - Duration::from_secs(10);

    loop {
        if ctrl_rx.try_recv().is_ok() {
            break;
        }
        if !ready && last_reopen.elapsed() >= Duration::from_secs(2) {
            last_reopen = Instant::now();
            ready = sink.reopen().is_ok();
        }

        let had_speech = queue
            .lock()
            .map(|mut q| q.next_frame(&mut frame))
            .unwrap_or(false);

        if ready && (had_speech || sink.capture_open()) {
            if let Err(err) = sink.write_frame(&frame) {
                eprintln!("gizlet-bt-remote: loopback write error: {err}");
                ready = false;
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
}

#[cfg(not(target_os = "linux"))]
struct NullSink;

#[cfg(not(target_os = "linux"))]
impl PlaybackSink for NullSink {
    fn write_frame(&mut self, _frame: &[i16; FRAME_SAMPLES]) -> Result<(), String> {
        Ok(())
    }

    fn capture_open(&self) -> bool {
        false
    }
}

#[cfg(target_os = "linux")]
struct LinuxAlsaSink {
    device: String,
    pcm: Option<AlsaPlayback>,
}

#[cfg(target_os = "linux")]
impl LinuxAlsaSink {
    fn open(device: String) -> Result<Self, String> {
        let pcm = AlsaPlayback::open(&device)?;
        Ok(Self { device, pcm: Some(pcm) })
    }
}

#[cfg(target_os = "linux")]
impl PlaybackSink for LinuxAlsaSink {
    fn write_frame(&mut self, frame: &[i16; FRAME_SAMPLES]) -> Result<(), String> {
        let Some(ref mut pcm) = self.pcm else {
            return Err("loopback closed".into());
        };
        if let Err(err) = pcm.write_frame(frame) {
            self.pcm = None;
            return Err(err);
        }
        Ok(())
    }

    fn capture_open(&self) -> bool {
        loopback_capture_open_for(&self.device)
    }

    fn reopen(&mut self) -> Result<(), String> {
        self.pcm = Some(AlsaPlayback::open(&self.device)?);
        Ok(())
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

    struct DummySink;
    impl PlaybackSink for DummySink {
        fn write_frame(&mut self, _frame: &[i16; FRAME_SAMPLES]) -> Result<(), String> {
            Ok(())
        }

        fn capture_open(&self) -> bool {
            false
        }
    }

    #[test]
    fn publishes_mic_route_only_after_alsa_writer_configures_loopback() {
        let dir = std::env::temp_dir().join(format!("gizlet-aloop-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dev_dir = dir.join("device");
        std::fs::create_dir_all(&dev_dir).unwrap();
        let route_path = dir.join("bt-mic.json");
        let route_during_open = route_path.clone();

        let writer = AloopWriter::start_with(
            "66:77:88:99:AA:BB",
            "Remote Mic",
            1,
            dev_dir,
            Some(route_path.clone()),
            move || {
                // Route file MUST NOT exist until initial ALSA configuration completes.
                assert!(!route_during_open.exists());
                Ok(DummySink)
            },
        );
        assert!(writer.is_some());
        assert!(route_path.exists());
        let parsed = bluetooth::read_atvv_mic_route_at(&route_path).unwrap();
        assert_eq!(parsed.mac, "66:77:88:99:AA:BB");
        assert_eq!(parsed.substream, 1);

        drop(writer);
        assert!(!route_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn does_not_publish_mic_route_when_alsa_writer_fails_to_open() {
        let dir = std::env::temp_dir().join(format!("gizlet-aloop-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dev_dir = dir.join("device");
        std::fs::create_dir_all(&dev_dir).unwrap();
        let route_path = dir.join("bt-mic.json");

        let writer = AloopWriter::start_with(
            "66:77:88:99:AA:BB",
            "Remote Mic",
            1,
            dev_dir,
            Some(route_path.clone()),
            || Err::<DummySink, String>("48 kHz rate lock".into()),
        );
        assert!(writer.is_none());
        assert!(!route_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
