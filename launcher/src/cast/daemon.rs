//! `gizlet-castd`: privileged background daemon (`gizlet-launcher --castd`)
//! serving `/run/gizlet/cast.sock` and owning the active AirPlay streaming
//! session across Launcher <-> game transitions.

use crate::cast::airplay::{self, ConnectOutcome, PendingPinSession};
#[cfg(target_os = "linux")]
use crate::cast::alac;
use crate::cast::audio;
use crate::cast::discovery;
use crate::cast::{
    status_path, CastAudioMode, CastConfig, CastDevice, CastPhase, CastQuality, CastRequest, CastResponse, CastSink,
    CastStatus, SCAN_TIMEOUT,
};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_RECONNECTS: usize = 3;

struct ActiveStream {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ActiveStream {
    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Shared daemon state with a strict two-lock hierarchy (`lifecycle` -> `state`):
/// - `lifecycle` serializes stream teardown/ALSA/Wi-Fi cleanup (`stop_active`)
///   against stream startup (`launch_stream`) so an older disconnect can never
///   restore ALSA/Wi-Fi over a newer cast session.
/// - `state` guards short in-memory status/generation updates and is NEVER held
///   while joining threads or performing network handshakes.
struct Daemon {
    lifecycle: Mutex<()>,
    state: Mutex<DaemonState>,
}

impl Daemon {
    fn new(prefix: PathBuf) -> Arc<Self> {
        Arc::new(Daemon {
            lifecycle: Mutex::new(()),
            state: Mutex::new(DaemonState::new(prefix)),
        })
    }
}

struct DaemonState {
    prefix: PathBuf,
    status: CastStatus,
    pending_pin: Option<PendingPinSession>,
    active: Option<ActiveStream>,
    wifi_ps_disabled: Option<String>,
    /// Monotonic generation bumped on every connect/disconnect/cancel so
    /// in-flight handshakes and exiting supervisors never clobber newer state.
    connect_gen: u64,
}

impl DaemonState {
    fn new(prefix: PathBuf) -> Self {
        let cfg = CastConfig::load(&prefix);
        let status = CastStatus {
            pid: std::process::id(),
            phase: CastPhase::Idle,
            device: None,
            quality: cfg.quality,
            audio_mode: cfg.audio_mode,
            audio_supported: audio::loopback_supported(),
            audio_active: false,
            rga_active: crate::cast::capture::find_rockchip_rga_device().is_some(),
            error: None,
        };
        let st = DaemonState {
            prefix,
            status,
            pending_pin: None,
            active: None,
            wifi_ps_disabled: None,
            connect_gen: 0,
        };
        st.publish_status();
        st
    }

    fn publish_status(&self) {
        if let Ok(bytes) = serde_json::to_vec(&self.status) {
            let _ = crate::write_atomic(&status_path(&self.prefix), &bytes);
        }
    }

    fn device_dir(&self) -> PathBuf {
        self.prefix.join("device")
    }
}

/// Stops any active stream or pending PIN session. Holds `lifecycle` across
/// thread join and ALSA/Wi-Fi restoration while releasing `state` before join
/// so the supervisor can finish without deadlocking AND a concurrent Connect
/// cannot install a new route until cleanup completes.
fn stop_active(daemon: &Arc<Daemon>) -> CastStatus {
    let _life = daemon.lifecycle.lock().unwrap();
    let (active, device_dir, wifi_iface, status) = {
        let mut guard = daemon.state.lock().unwrap();
        guard.connect_gen = guard.connect_gen.wrapping_add(1);
        guard.pending_pin = None;
        let active = guard.active.take();
        let wifi_iface = guard.wifi_ps_disabled.take();
        let device_dir = guard.device_dir();
        guard.status.phase = CastPhase::Idle;
        guard.status.device = None;
        guard.status.audio_active = false;
        guard.status.error = None;
        guard.publish_status();
        (active, device_dir, wifi_iface, guard.status.clone())
    };
    if let Some(mut active) = active {
        active.stop_and_join();
    }
    audio::restore_route(&device_dir);
    if let Some(iface) = wifi_iface {
        set_wifi_power_save(&iface, true);
    }
    status
}

/// Runs the `gizlet-castd` daemon until SIGTERM / SIGINT.
pub fn run(prefix: PathBuf) -> Result<(), String> {
    #[cfg(not(unix))]
    {
        let _ = prefix;
        return Err("gizlet-castd only runs on Unix".into());
    }

    #[cfg(unix)]
    {
        use std::os::unix::net::UnixListener;

        // Run at lower CPU priority so games and UI stay responsive.
        unsafe {
            libc::nice(10);
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        }

        let sock_path = crate::cast::socket_path(&prefix);
        if let Some(dir) = sock_path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).map_err(|e| format!("cannot bind {}: {e}", sock_path.display()))?;
        let _ = listener.set_nonblocking(true);

        let daemon = Daemon::new(prefix.clone());
        let shutdown = Arc::new(AtomicBool::new(false));
        install_signal_handlers(&shutdown);

        // Background suspend detector: if the system suspends to RAM (CLOCK_BOOTTIME
        // jumps ahead of CLOCK_MONOTONIC) or backlight turns off while casting,
        // tear down the AirPlay session cleanly and restore audio routing.
        let sleep_daemon = daemon.clone();
        let sleep_stop = shutdown.clone();
        std::thread::spawn(move || {
            let mut last_delta = boottime_minus_monotonic_ms();
            while !sleep_stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                let delta = boottime_minus_monotonic_ms();
                let woke_from_suspend = delta.saturating_sub(last_delta) > 3000;
                last_delta = delta;
                if woke_from_suspend || backlight_blanked() {
                    let is_active = sleep_daemon.state.lock().unwrap().status.is_active();
                    if is_active {
                        eprintln!("gizlet-castd: sleep detected, disconnecting active cast session");
                        stop_active(&sleep_daemon);
                    }
                }
            }
        });

        while !shutdown.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let d = daemon.clone();
                    std::thread::spawn(move || handle_client(stream, d));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(e) => {
                    eprintln!("gizlet-castd: accept error: {e}");
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }

        stop_active(&daemon);
        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_file(status_path(&prefix));
        Ok(())
    }
}

#[cfg(unix)]
fn handle_client(mut stream: std::os::unix::net::UnixStream, daemon: Arc<Daemon>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        return;
    }
    let resp = match serde_json::from_str::<CastRequest>(&line) {
        Ok(req) => dispatch(req, &daemon),
        Err(e) => CastResponse::Error(format!("invalid request: {e}")),
    };
    if let Ok(mut out) = serde_json::to_vec(&resp) {
        out.push(b'\n');
        let _ = stream.write_all(&out);
    }
}

fn dispatch(req: CastRequest, daemon: &Arc<Daemon>) -> CastResponse {
    match req {
        CastRequest::Status => {
            let guard = daemon.state.lock().unwrap();
            CastResponse::Status(guard.status.clone())
        }
        CastRequest::Scan => match discovery::scan(SCAN_TIMEOUT) {
            Ok(devices) => CastResponse::Devices(devices),
            Err(e) => CastResponse::Error(e),
        },
        CastRequest::Disconnect | CastRequest::CancelPin => CastResponse::Status(stop_active(daemon)),
        CastRequest::SetOptions { quality, audio_mode } => {
            let restart_device = {
                let _life = daemon.lifecycle.lock().unwrap();
                let mut guard = daemon.state.lock().unwrap();
                let mut quality_changed = false;
                let mut audio_changed = false;
                if let Some(q) = quality {
                    if guard.status.quality != q {
                        guard.status.quality = q;
                        quality_changed = true;
                    }
                }
                if let Some(m) = audio_mode {
                    if guard.status.audio_mode != m {
                        guard.status.audio_mode = m;
                        audio_changed = true;
                    }
                }
                let cfg = CastConfig {
                    quality: guard.status.quality,
                    audio_mode: guard.status.audio_mode,
                };
                let _ = cfg.save(&guard.prefix);
                if audio_changed && guard.status.is_casting() && guard.status.audio_active {
                    if let Some(dev) = &guard.status.device {
                        let _ = audio::apply_route(&dev.name, guard.status.audio_mode);
                    }
                }
                guard.publish_status();
                if quality_changed && guard.status.is_casting() {
                    guard.status.device.clone()
                } else {
                    None
                }
            };
            if let Some(device) = restart_device {
                return start_connect(device, daemon);
            }
            CastResponse::Status(daemon.state.lock().unwrap().status.clone())
        }
        CastRequest::Connect { device } => start_connect(device, daemon),
        CastRequest::SubmitPin { device_id, pin } => finish_pin(&device_id, &pin, daemon),
    }
}

fn start_connect(device: CastDevice, daemon: &Arc<Daemon>) -> CastResponse {
    stop_active(daemon);

    let (prefix, quality, audio_mode, my_gen, with_audio) = {
        let mut guard = daemon.state.lock().unwrap();
        // Reload persisted options so changes made while the daemon was idle take effect.
        let cfg = CastConfig::load(&guard.prefix);
        guard.status.quality = cfg.quality;
        guard.status.audio_mode = cfg.audio_mode;
        guard.connect_gen = guard.connect_gen.wrapping_add(1);
        let my_gen = guard.connect_gen;
        let with_audio = audio::ensure_loopback_available();
        guard.status.phase = CastPhase::Connecting;
        guard.status.device = Some(device.clone());
        guard.status.error = None;
        guard.status.audio_supported = with_audio;
        guard.publish_status();
        (guard.prefix.clone(), guard.status.quality, guard.status.audio_mode, my_gen, with_audio)
    };

    let (w, h) = quality.dimensions();
    match airplay::connect(&prefix, &device, with_audio, w, h) {
        Ok(ConnectOutcome::PinRequired(pending)) => {
            let mut guard = daemon.state.lock().unwrap();
            if guard.connect_gen != my_gen {
                return CastResponse::Status(guard.status.clone());
            }
            guard.pending_pin = Some(pending);
            guard.status.phase = CastPhase::PinRequired;
            guard.status.device = Some(device);
            guard.publish_status();
            CastResponse::Status(guard.status.clone())
        }
        Ok(ConnectOutcome::Connected(session)) => {
            let status = launch_stream(session, quality, audio_mode, my_gen, daemon);
            CastResponse::Status(status)
        }
        Err(err) => {
            let mut guard = daemon.state.lock().unwrap();
            if guard.connect_gen != my_gen {
                return CastResponse::Status(guard.status.clone());
            }
            guard.status.phase = CastPhase::Error;
            guard.status.error = Some(err.clone());
            guard.publish_status();
            CastResponse::Error(err)
        }
    }
}

fn finish_pin(device_id: &str, pin: &str, daemon: &Arc<Daemon>) -> CastResponse {
    let (pending, prefix, device, quality, audio_mode, my_gen) = {
        let mut guard = daemon.state.lock().unwrap();
        let Some(pending) = guard.pending_pin.take() else {
            return CastResponse::Error("no pending PIN pairing".into());
        };
        if !pending.device.id.eq_ignore_ascii_case(device_id) {
            guard.pending_pin = Some(pending);
            return CastResponse::Error("PIN device mismatch".into());
        }
        let device = pending.device.clone();
        let my_gen = guard.connect_gen;
        guard.status.phase = CastPhase::Connecting;
        guard.publish_status();
        (pending, guard.prefix.clone(), device, guard.status.quality, guard.status.audio_mode, my_gen)
    };

    match pending.finish(pin) {
        Ok(session) => {
            let status = launch_stream(session, quality, audio_mode, my_gen, daemon);
            CastResponse::Status(status)
        }
        Err(err) => {
            // Check whether the user cancelled while verification was in flight.
            {
                let guard = daemon.state.lock().unwrap();
                if guard.connect_gen != my_gen {
                    return CastResponse::Status(guard.status.clone());
                }
            }
            // Re-establish a fresh pending PIN session so the user can retry without reconnecting.
            let with_audio = audio::ensure_loopback_available();
            let (w, h) = quality.dimensions();
            let retry_pending = match airplay::connect(&prefix, &device, with_audio, w, h) {
                Ok(ConnectOutcome::PinRequired(fresh)) => Some(fresh),
                Ok(ConnectOutcome::Connected(mut unexpected)) => {
                    unexpected.teardown();
                    None
                }
                Err(_) => None,
            };
            let mut guard = daemon.state.lock().unwrap();
            if guard.connect_gen != my_gen {
                return CastResponse::Status(guard.status.clone());
            }
            if let Some(fresh) = retry_pending {
                guard.pending_pin = Some(fresh);
                guard.status.phase = CastPhase::PinRequired;
                guard.status.device = Some(device);
                guard.status.error = Some(err.clone());
            } else {
                guard.status.phase = CastPhase::Error;
                guard.status.error = Some(err.clone());
            }
            guard.publish_status();
            CastResponse::Error(err)
        }
    }
}

fn launch_stream(
    mut session: airplay::AirPlaySession,
    quality: CastQuality,
    audio_mode: CastAudioMode,
    my_gen: u64,
    daemon: &Arc<Daemon>,
) -> CastStatus {
    let device = session.device.clone();
    let audio_active = session.has_audio();
    let stale_status = {
        // Hold lifecycle lock while applying ALSA/Wi-Fi and spawning the worker
        // so an in-progress `stop_active()` finishes cleanly first.
        let _life = daemon.lifecycle.lock().unwrap();
        let mut guard = daemon.state.lock().unwrap();
        if guard.connect_gen != my_gen {
            guard.status.clone()
        } else {
            if audio_active {
                if let Err(e) = audio::apply_route(&device.name, audio_mode) {
                    eprintln!("gizlet-castd: cannot write asound.conf: {e}");
                }
            }
            if let Some(iface) = primary_wifi_interface() {
                if set_wifi_power_save(&iface, false) {
                    guard.wifi_ps_disabled = Some(iface);
                }
            }
            guard.status.phase = CastPhase::Casting;
            guard.status.device = Some(device.clone());
            guard.status.audio_active = audio_active;
            guard.status.error = None;
            guard.publish_status();

            let prefix = guard.prefix.clone();
            let stop = Arc::new(AtomicBool::new(false));
            let worker_stop = stop.clone();
            let worker_daemon = daemon.clone();
            let handle = std::thread::spawn(move || {
                stream_supervisor(prefix, device, session, quality, my_gen, worker_stop, worker_daemon);
            });
            guard.active = Some(ActiveStream {
                stop,
                handle: Some(handle),
            });
            return guard.status.clone();
        }
    };
    // Cancelled before stream launched: cleanly tear down outside the lock.
    session.teardown();
    stale_status
}

fn stream_supervisor(
    prefix: PathBuf,
    device: CastDevice,
    initial_session: airplay::AirPlaySession,
    quality: CastQuality,
    my_gen: u64,
    stop: Arc<AtomicBool>,
    daemon: Arc<Daemon>,
) {
    let mut current = Some(initial_session);
    let mut attempt = 0usize;

    while !stop.load(Ordering::Relaxed) {
        let session = match current.take() {
            Some(s) => s,
            None => {
                {
                    let mut guard = daemon.state.lock().unwrap();
                    if guard.connect_gen != my_gen {
                        return;
                    }
                    guard.status.phase = CastPhase::Reconnecting;
                    guard.publish_status();
                }
                std::thread::sleep(Duration::from_millis(800 * (attempt as u64).min(3)));
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let with_audio = audio::ensure_loopback_available();
                let (w, h) = quality.dimensions();
                match airplay::connect(&prefix, &device, with_audio, w, h) {
                    Ok(ConnectOutcome::Connected(mut s)) => {
                        let new_audio = s.has_audio();
                        let (prev_audio, audio_mode) = {
                            let guard = daemon.state.lock().unwrap();
                            if guard.connect_gen != my_gen || stop.load(Ordering::Relaxed) {
                                drop(guard);
                                s.teardown();
                                return;
                            }
                            (guard.status.audio_active, guard.status.audio_mode)
                        };
                        // Reconcile ALSA routing whenever reconnected audio availability changes.
                        if new_audio {
                            if let Err(e) = audio::apply_route(&device.name, audio_mode) {
                                eprintln!("gizlet-castd: cannot write asound.conf on reconnect: {e}");
                            }
                        } else if prev_audio {
                            audio::restore_route(&prefix.join("device"));
                        }
                        let mut guard = daemon.state.lock().unwrap();
                        if guard.connect_gen != my_gen || stop.load(Ordering::Relaxed) {
                            drop(guard);
                            if new_audio {
                                audio::restore_route(&prefix.join("device"));
                            }
                            s.teardown();
                            return;
                        }
                        guard.status.phase = CastPhase::Casting;
                        guard.status.audio_active = new_audio;
                        guard.publish_status();
                        s
                    }
                    Ok(ConnectOutcome::PinRequired(_)) => {
                        let mut guard = daemon.state.lock().unwrap();
                        if guard.connect_gen != my_gen {
                            return;
                        }
                        guard.status.phase = CastPhase::Error;
                        guard.status.error = Some("receiver requested PIN again".into());
                        guard.publish_status();
                        break;
                    }
                    Err(e) => {
                        attempt += 1;
                        if attempt > MAX_RECONNECTS {
                            let mut guard = daemon.state.lock().unwrap();
                            if guard.connect_gen != my_gen {
                                return;
                            }
                            guard.status.phase = CastPhase::Error;
                            guard.status.error = Some(e);
                            guard.status.audio_active = false;
                            guard.publish_status();
                            break;
                        }
                        continue;
                    }
                }
            }
        };

        let run_err = run_one_session(session, quality, stop.clone());
        if stop.load(Ordering::Relaxed) {
            break;
        }
        attempt += 1;
        eprintln!("gizlet-castd: session interrupted ({:?}), reconnect attempt {attempt}/{MAX_RECONNECTS}", run_err);
        if attempt > MAX_RECONNECTS {
            let mut guard = daemon.state.lock().unwrap();
            if guard.connect_gen != my_gen {
                return;
            }
            guard.status.phase = CastPhase::Error;
            guard.status.error = run_err.err();
            guard.status.audio_active = false;
            guard.publish_status();
            break;
        }
    }

    // Only perform cleanup if this supervisor still owns the active generation.
    // When cancelled via `stop_active()`, the caller already restored audio/Wi-Fi.
    let wifi_iface = {
        let mut guard = daemon.state.lock().unwrap();
        if guard.connect_gen != my_gen {
            return;
        }
        let iface = guard.wifi_ps_disabled.take();
        if guard.status.phase != CastPhase::Error {
            guard.status.phase = CastPhase::Idle;
            guard.status.device = None;
        }
        guard.status.audio_active = false;
        guard.publish_status();
        iface
    };
    audio::restore_route(&prefix.join("device"));
    if let Some(iface) = wifi_iface {
        set_wifi_power_save(&iface, true);
    }
}

fn run_one_session(
    mut session: airplay::AirPlaySession,
    quality: CastQuality,
    outer_stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let session_stop = Arc::new(AtomicBool::new(false));
    let audio_sender = session.take_audio_sender();

    // Audio capture thread (only active when snd-aloop + AirPlay audio stream are up).
    #[cfg(target_os = "linux")]
    let audio_handle = audio_sender.map(|mut tx| {
        let astop = session_stop.clone();
        let ostop = outer_stop.clone();
        std::thread::spawn(move || {
            let Ok(mut cap) = audio::LoopbackCapture::open() else {
                eprintln!("gizlet-castd: unable to open hw:Loopback,1,0 for audio capture");
                return;
            };
            let mut vol = audio::SystemVolumeTracker::new();
            let mut gain = vol.read_gain();
            let mut last_vol_poll = Instant::now();
            let mut pcm = [0u8; alac::PCM_BYTES_PER_PACKET];
            while !astop.load(Ordering::Relaxed) && !ostop.load(Ordering::Relaxed) {
                if last_vol_poll.elapsed() >= Duration::from_millis(150) {
                    gain = vol.read_gain();
                    last_vol_poll = Instant::now();
                }
                match cap.read_frames(&mut pcm, alac::FRAMES_PER_PACKET) {
                    Ok(_) => {
                        audio::scale_pcm_s16le(&mut pcm, gain);
                        let _ = tx.send_pcm(&pcm);
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        })
    });
    #[cfg(not(target_os = "linux"))]
    let _ = audio_sender;

    let session_arc = Arc::new(Mutex::new(session));

    // Keepalive thread: POST /feedback every 2 seconds.
    let ka_session = session_arc.clone();
    let ka_stop = session_stop.clone();
    let ka_outer = outer_stop.clone();
    let ka_handle = std::thread::spawn(move || {
        let mut last = Instant::now();
        while !ka_stop.load(Ordering::Relaxed) && !ka_outer.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
            if last.elapsed() >= Duration::from_secs(2) {
                last = Instant::now();
                let res = ka_session.lock().unwrap().keepalive();
                if let Err(e) = res {
                    eprintln!("gizlet-castd: keepalive failed: {e}");
                    ka_stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    });

    // Forward outer stop signal to session_stop.
    let fwd_stop = session_stop.clone();
    let fwd_outer = outer_stop.clone();
    let fwd_done = Arc::new(AtomicBool::new(false));
    let fwd_done_w = fwd_done.clone();
    let fwd_handle = std::thread::spawn(move || {
        while !fwd_done_w.load(Ordering::Relaxed) {
            if fwd_outer.load(Ordering::Relaxed) {
                fwd_stop.store(true, Ordering::Relaxed);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });

    let (w, h) = quality.dimensions();
    let fps = quality.fps();
    let kbps = quality.kbps();
    let video_err = Arc::new(Mutex::new(None::<String>));

    #[cfg(target_os = "linux")]
    let cap_res = {
        let vs = session_arc.clone();
        let verr = video_err.clone();
        crate::cast::capture::linux::stream_h264(w, h, fps, kbps, session_stop.clone(), move |au| {
            let res = vs.lock().unwrap().send_video_au(au);
            if let Err(e) = res {
                *verr.lock().unwrap() = Some(e);
                false
            } else {
                true
            }
        })
    };
    #[cfg(not(target_os = "linux"))]
    let cap_res: Result<(), String> = {
        let _ = (w, h, fps, kbps);
        while !session_stop.load(Ordering::Relaxed) && !outer_stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    };

    session_stop.store(true, Ordering::Relaxed);
    fwd_done.store(true, Ordering::Relaxed);
    let _ = fwd_handle.join();
    let _ = ka_handle.join();
    #[cfg(target_os = "linux")]
    if let Some(h) = audio_handle {
        let _ = h.join();
    }
    session_arc.lock().unwrap().teardown();

    if let Some(e) = video_err.lock().unwrap().take() {
        return Err(e);
    }
    cap_res
}

fn primary_wifi_interface() -> Option<String> {
    #[cfg(target_os = "linux")]
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().join("wireless").is_dir() {
                return Some(name);
            }
        }
    }
    None
}

/// Attempts to toggle Wi-Fi power-save via `iw` (no-op on `aic8800_fdrv` which
/// uses modprobe `ps_on=0` and returns `EOPNOTSUPP` to runtime nl80211 calls).
fn set_wifi_power_save(iface: &str, on: bool) -> bool {
    let mode = if on { "on" } else { "off" };
    std::process::Command::new("iw")
        .args(["dev", iface, "set", "power_save", mode])
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn boottime_minus_monotonic_ms() -> u64 {
    unsafe {
        let mut bt: libc::timespec = std::mem::zeroed();
        let mut mt: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut bt);
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut mt);
        let bt_ms = (bt.tv_sec as i64) * 1000 + (bt.tv_nsec as i64) / 1_000_000;
        let mt_ms = (mt.tv_sec as i64) * 1000 + (mt.tv_nsec as i64) / 1_000_000;
        (bt_ms - mt_ms).max(0) as u64
    }
}

#[cfg(not(target_os = "linux"))]
fn boottime_minus_monotonic_ms() -> u64 {
    0
}

#[cfg(target_os = "linux")]
fn backlight_blanked() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/backlight") else {
        return false;
    };
    for e in entries.flatten() {
        let p = e.path().join("bl_power");
        if let Ok(s) = std::fs::read_to_string(p) {
            if s.trim() == "4" {
                return true;
            }
        }
    }
    false
}

#[cfg(not(target_os = "linux"))]
fn backlight_blanked() -> bool {
    false
}

#[cfg(unix)]
fn install_signal_handlers(shutdown: &Arc<AtomicBool>) {
    static STOP_FLAG: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    let _ = STOP_FLAG.set(shutdown.clone());
    extern "C" fn on_sig(_sig: libc::c_int) {
        if let Some(flag) = STOP_FLAG.get() {
            flag.store(true, Ordering::SeqCst);
        }
    }
    unsafe {
        libc::signal(libc::SIGTERM, on_sig as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_sig as *const () as libc::sighandler_t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cast::CastProtocol;

    #[test]
    fn stop_active_joins_worker_that_acquires_state_lock_without_deadlock() {
        let dir = std::env::temp_dir().join(format!("gizlet-castd-deadlock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let daemon = Daemon::new(dir.clone());

        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_daemon = daemon.clone();
        let handle = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            // Mirrors `stream_supervisor` locking `state` right before exiting.
            let _guard = worker_daemon.state.lock().unwrap();
        });
        {
            let mut guard = daemon.state.lock().unwrap();
            guard.status.phase = CastPhase::Casting;
            guard.active = Some(ActiveStream {
                stop,
                handle: Some(handle),
            });
        }

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let stop_daemon = daemon.clone();
        std::thread::spawn(move || {
            let status = stop_active(&stop_daemon);
            let _ = done_tx.send(status);
        });
        let status = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("stop_active must release mutex before joining supervisor");
        assert_eq!(status.phase, CastPhase::Idle);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_connect_reloads_idle_config_and_disconnect_bumps_generation() {
        let dir = std::env::temp_dir().join(format!("gizlet-castd-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let daemon = Daemon::new(dir.clone());
        assert_eq!(daemon.state.lock().unwrap().status.quality, CastQuality::Smooth);

        // Simulate Launcher writing updated options to disk while daemon is idle.
        let updated = CastConfig {
            quality: CastQuality::Standard,
            audio_mode: CastAudioMode::Both,
        };
        updated.save(&dir).unwrap();

        // Connecting to an unreachable local port immediately fails, but first reloads config.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        let dev = CastDevice {
            id: "dead".into(),
            name: "Dead TV".into(),
            address: "127.0.0.1".into(),
            port: dead_port,
            model: String::new(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
        };
        let _ = start_connect(dev, &daemon);
        {
            let guard = daemon.state.lock().unwrap();
            assert_eq!(guard.status.quality, CastQuality::Standard);
            assert_eq!(guard.status.audio_mode, CastAudioMode::Both);
            assert!(guard.connect_gen >= 2);
        }
        let gen_before = daemon.state.lock().unwrap().connect_gen;
        let status = stop_active(&daemon);
        assert_eq!(status.phase, CastPhase::Idle);
        assert_eq!(daemon.state.lock().unwrap().connect_gen, gen_before + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
