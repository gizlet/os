//! `gizlet-castd`: privileged background daemon (`gizlet-launcher --castd`)
//! serving `/run/gizlet/cast.sock` and owning the active AirPlay streaming
//! session across Launcher <-> game transitions.

use crate::airplay::{self, ConnectOutcome, PendingPinSession};
#[cfg(target_os = "linux")]
use crate::alac;
use crate::audio::{self, CastAudioCapture};
use crate::discovery;
use crate::{CastConfig, CastRequest, CastResponse, CastSink, SCAN_TIMEOUT};
use gizlet_device::cast_status::{status_path, CastAudioMode, CastDevice, CastMode, CastPhase, CastQuality, CastStatus};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_RECONNECTS: usize = 3;

fn encode_audio_mode(mode: CastAudioMode) -> u8 {
    match mode {
        CastAudioMode::TvOnly => 0,
        CastAudioMode::Both => 1,
    }
}

#[cfg(any(target_os = "linux", test))]
fn decode_audio_mode(raw: u8) -> CastAudioMode {
    match raw {
        1 => CastAudioMode::Both,
        _ => CastAudioMode::TvOnly,
    }
}

struct ActiveStream {
    stop: Arc<AtomicBool>,
    desired_audio_mode: Arc<AtomicU8>,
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
/// - `lifecycle` serializes stream teardown/Wi-Fi cleanup (`stop_active`)
///   against stream startup (`launch_stream`).
/// - `state` guards short in-memory status/generation updates and is NEVER held
///   while joining threads or performing network handshakes.
struct Daemon {
    lifecycle: Mutex<()>,
    state: Mutex<DaemonState>,
    wifi_ps_run_dir: PathBuf,
    wifi_ps_backend: Arc<dyn gizlet_device::wifi_power_save::Backend>,
    lan_is_idle: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Daemon {
    fn new(prefix: PathBuf) -> Arc<Self> {
        let wifi_ps_run_dir = gizlet_device::wifi_power_save::default_run_dir(&prefix);
        Arc::new(Daemon {
            lifecycle: Mutex::new(()),
            state: Mutex::new(DaemonState::new(prefix)),
            wifi_ps_run_dir,
            wifi_ps_backend: Arc::new(gizlet_device::wifi_power_save::SystemBackend),
            lan_is_idle: Arc::new(|| {
                gizlet_device::lan::query_status_quick().is_ok_and(|st| !st.is_active())
            }),
        })
    }

    #[cfg(test)]
    fn with_wifi_ps(
        prefix: PathBuf,
        wifi_ps_run_dir: PathBuf,
        wifi_ps_backend: Arc<dyn gizlet_device::wifi_power_save::Backend>,
        lan_is_idle: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Daemon {
            lifecycle: Mutex::new(()),
            state: Mutex::new(DaemonState::new(prefix)),
            wifi_ps_run_dir,
            wifi_ps_backend,
            lan_is_idle,
        })
    }
}

fn release_cast_wifi_ps(daemon: &Daemon, prefix: &std::path::Path) {
    let lan_probe = daemon.lan_is_idle.clone();
    gizlet_device::wifi_power_save::release_with_lan_probe_at(
        prefix,
        &daemon.wifi_ps_run_dir,
        gizlet_device::wifi_power_save::LeaseReason::Cast,
        move || lan_probe(),
        daemon.wifi_ps_backend.as_ref(),
    );
}

struct DaemonState {
    prefix: PathBuf,
    status: CastStatus,
    pending_pin: Option<PendingPinSession>,
    active: Option<ActiveStream>,
    wifi_ps_held: bool,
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
            mode: CastMode::Screen,
            device: None,
            quality: cfg.quality,
            audio_mode: cfg.audio_mode,
            audio_supported: audio::audio_supported(),
            audio_active: false,
            rga_active: crate::capture::find_rockchip_rga_device().is_some(),
            error: None,
        };
        let st = DaemonState {
            prefix,
            status,
            pending_pin: None,
            active: None,
            wifi_ps_held: false,
            connect_gen: 0,
        };
        st.publish_status();
        st
    }

    fn publish_status(&self) {
        if let Ok(bytes) = serde_json::to_vec(&self.status) {
            let _ = gizlet_base::write_atomic(&status_path(&self.prefix), &bytes);
        }
    }
}

fn open_audio_capture(want_audio: bool, mode: CastAudioMode) -> Option<CastAudioCapture> {
    if !want_audio {
        return None;
    }
    match CastAudioCapture::open(mode) {
        Ok(cap) => Some(cap),
        Err(e) => {
            eprintln!("gizlet-castd: PipeWire audio capture unavailable ({e}), continuing video-only");
            None
        }
    }
}

/// Acquires `daemon.lifecycle` from inside `stream_supervisor` without deadlocking
/// if `stop_active()` is concurrently holding `lifecycle` while joining this thread.
fn try_lock_lifecycle<'a>(
    daemon: &'a Arc<Daemon>,
    stop: &AtomicBool,
) -> Option<std::sync::MutexGuard<'a, ()>> {
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        match daemon.lifecycle.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
        }
    }
}

/// Stops any active stream or pending PIN session. Holds `lifecycle` across
/// thread join and Wi-Fi restoration while releasing `state` before join.
fn stop_active(daemon: &Arc<Daemon>) -> CastStatus {
    let _life = daemon.lifecycle.lock().unwrap();
    let (active, wifi_ps_held, prefix, status) = {
        let mut guard = daemon.state.lock().unwrap();
        guard.connect_gen = guard.connect_gen.wrapping_add(1);
        guard.pending_pin = None;
        let active = guard.active.take();
        let wifi_ps_held = std::mem::take(&mut guard.wifi_ps_held);
        let prefix = guard.prefix.clone();
        guard.status.phase = CastPhase::Idle;
        guard.status.mode = CastMode::Screen;
        guard.status.device = None;
        guard.status.audio_active = false;
        guard.status.error = None;
        guard.publish_status();
        (active, wifi_ps_held, prefix, guard.status.clone())
    };
    if let Some(mut active) = active {
        active.stop_and_join();
    }
    if wifi_ps_held {
        release_cast_wifi_ps(daemon, &prefix);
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

        unsafe {
            libc::nice(10);
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        }

        let sock_path = crate::socket_path(&prefix);
        if let Some(dir) = sock_path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| format!("cannot bind {}: {e}", sock_path.display()))?;
        let _ = listener.set_nonblocking(true);

        let daemon = Daemon::new(prefix.clone());
        gizlet_device::osd_mirror::remove_stale(&prefix);
        gizlet_device::wifi_power_save::reconcile_at(
            &prefix,
            &daemon.wifi_ps_run_dir,
            daemon.wifi_ps_backend.as_ref(),
        );
        let shutdown = Arc::new(AtomicBool::new(false));
        install_signal_handlers(&shutdown);

        // Background suspend detector: if the system suspends to RAM (any mode) or
        // the backlight turns off while screen-mirroring, tear down cleanly.
        // Audio-only sessions keep playing while the screen backlight is off.
        let sleep_daemon = daemon.clone();
        let sleep_stop = shutdown.clone();
        std::thread::spawn(move || {
            let mut last_delta = boottime_minus_monotonic_ms();
            while !sleep_stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                let delta = boottime_minus_monotonic_ms();
                let woke_from_suspend = delta.saturating_sub(last_delta) > 3000;
                last_delta = delta;
                let backlight_off = backlight_blanked();
                if woke_from_suspend || backlight_off {
                    let should_stop = {
                        let guard = sleep_daemon.state.lock().unwrap();
                        should_disconnect_on_power_event(&guard.status, woke_from_suspend, backlight_off)
                    };
                    if should_stop {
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
        CastRequest::Scan => match discovery::scan_all(SCAN_TIMEOUT) {
            Ok(devices) => CastResponse::Devices(devices),
            Err(e) => CastResponse::Error(e),
        },
        CastRequest::Disconnect | CastRequest::CancelPin => CastResponse::Status(stop_active(daemon)),
        CastRequest::SetOptions { quality, audio_mode } => {
            let restart_device = {
                let _life = daemon.lifecycle.lock().unwrap();
                let mut guard = daemon.state.lock().unwrap();
                let mut quality_changed = false;
                if let Some(q) = quality {
                    if guard.status.quality != q {
                        guard.status.quality = q;
                        quality_changed = true;
                    }
                }
                if let Some(m) = audio_mode {
                    if guard.status.audio_mode != m {
                        guard.status.audio_mode = m;
                        if guard.status.is_screen_casting() {
                            if let Some(active) = &guard.active {
                                active
                                    .desired_audio_mode
                                    .store(encode_audio_mode(m), Ordering::Release);
                            }
                        }
                    }
                }
                let cfg = CastConfig {
                    quality: guard.status.quality,
                    audio_mode: guard.status.audio_mode,
                };
                let _ = cfg.save(&guard.prefix);
                guard.publish_status();
                if quality_changed && guard.status.is_screen_casting() {
                    guard.status.device.clone()
                } else {
                    None
                }
            };
            if let Some(device) = restart_device {
                return start_connect(device, CastMode::Screen, daemon);
            }
            CastResponse::Status(daemon.state.lock().unwrap().status.clone())
        }
        CastRequest::Connect { device, mode } => start_connect(device, mode, daemon),
        CastRequest::SubmitPin { device_id, pin } => finish_pin(&device_id, &pin, daemon),
    }
}

fn should_disconnect_on_power_event(
    status: &CastStatus,
    woke_from_suspend: bool,
    backlight_off: bool,
) -> bool {
    status.is_active() && (woke_from_suspend || (backlight_off && status.mode == CastMode::Screen))
}

fn current_volume_level() -> f32 {
    audio::SystemVolumeTracker::new().read_level()
}

fn start_connect(device: CastDevice, mode: CastMode, daemon: &Arc<Daemon>) -> CastResponse {
    stop_active(daemon);

    let (prefix, quality, audio_mode, my_gen, with_audio) = {
        let mut guard = daemon.state.lock().unwrap();
        let cfg = CastConfig::load(&guard.prefix);
        guard.status.quality = cfg.quality;
        guard.status.audio_mode = cfg.audio_mode;
        guard.connect_gen = guard.connect_gen.wrapping_add(1);
        let my_gen = guard.connect_gen;
        let with_audio = audio::audio_supported();
        guard.status.phase = CastPhase::Connecting;
        guard.status.mode = mode;
        guard.status.device = Some(device.clone());
        guard.status.error = None;
        guard.status.audio_supported = with_audio;
        guard.publish_status();
        (
            guard.prefix.clone(),
            guard.status.quality,
            guard.status.audio_mode,
            my_gen,
            with_audio,
        )
    };

    if mode == CastMode::Audio && !with_audio {
        let err = "PipeWire audio is unavailable".to_string();
        let mut guard = daemon.state.lock().unwrap();
        if guard.connect_gen == my_gen {
            guard.status.phase = CastPhase::Error;
            guard.status.error = Some(err.clone());
            guard.publish_status();
        }
        return CastResponse::Error(err);
    }

    let (w, h) = quality.dimensions();
    let initial_vol = if mode == CastMode::Audio {
        current_volume_level()
    } else {
        1.0
    };
    match airplay::connect_with_mode(&prefix, &device, mode, with_audio, w, h, initial_vol) {
        Ok(ConnectOutcome::PinRequired(pending)) => {
            let mut guard = daemon.state.lock().unwrap();
            if guard.connect_gen != my_gen {
                return CastResponse::Status(guard.status.clone());
            }
            guard.pending_pin = Some(pending);
            guard.status.phase = CastPhase::PinRequired;
            guard.status.mode = mode;
            guard.status.device = Some(device);
            guard.publish_status();
            CastResponse::Status(guard.status.clone())
        }
        Ok(ConnectOutcome::Connected(session)) => {
            match launch_stream(session, quality, audio_mode, my_gen, daemon) {
                Ok(status) => CastResponse::Status(status),
                Err(err) => CastResponse::Error(err),
            }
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
    let (pending, prefix, device, mode, quality, audio_mode, my_gen) = {
        let mut guard = daemon.state.lock().unwrap();
        let Some(pending) = guard.pending_pin.take() else {
            return CastResponse::Error("no pending PIN pairing".into());
        };
        if !pending.device.id.eq_ignore_ascii_case(device_id) {
            guard.pending_pin = Some(pending);
            return CastResponse::Error("PIN device mismatch".into());
        }
        let device = pending.device.clone();
        let mode = pending.mode;
        let my_gen = guard.connect_gen;
        guard.status.phase = CastPhase::Connecting;
        guard.status.mode = mode;
        guard.publish_status();
        (
            pending,
            guard.prefix.clone(),
            device,
            mode,
            guard.status.quality,
            guard.status.audio_mode,
            my_gen,
        )
    };

    match pending.finish(pin) {
        Ok(session) => match launch_stream(session, quality, audio_mode, my_gen, daemon) {
            Ok(status) => CastResponse::Status(status),
            Err(err) => CastResponse::Error(err),
        },
        Err(err) => {
            {
                let guard = daemon.state.lock().unwrap();
                if guard.connect_gen != my_gen {
                    return CastResponse::Status(guard.status.clone());
                }
            }
            let with_audio = audio::audio_supported();
            let (w, h) = quality.dimensions();
            let initial_vol = if mode == CastMode::Audio {
                current_volume_level()
            } else {
                1.0
            };
            let retry_pending = match airplay::connect_with_mode(&prefix, &device, mode, with_audio, w, h, initial_vol) {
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
                guard.status.mode = mode;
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
) -> Result<CastStatus, String> {
    let device = session.device.clone();
    let mode = session.mode();
    let want_audio = session.has_audio();
    let effective_audio_mode = match mode {
        CastMode::Screen => audio_mode,
        CastMode::Audio => CastAudioMode::TvOnly,
    };
    let mut audio_open_err: Option<String> = None;
    let stale_status = {
        let _life = daemon.lifecycle.lock().unwrap();
        let is_stale = daemon.state.lock().unwrap().connect_gen != my_gen;
        if is_stale {
            daemon.state.lock().unwrap().status.clone()
        } else {
            let initial_capture = match mode {
                CastMode::Screen => open_audio_capture(want_audio, effective_audio_mode),
                CastMode::Audio => match CastAudioCapture::open(CastAudioMode::TvOnly) {
                    Ok(cap) => Some(cap),
                    Err(e) => {
                        audio_open_err = Some(format!("PipeWire audio capture failed: {e}"));
                        None
                    }
                },
            };
            if let Some(err) = audio_open_err.clone() {
                let mut guard = daemon.state.lock().unwrap();
                if guard.connect_gen == my_gen {
                    guard.status.phase = CastPhase::Error;
                    guard.status.audio_active = false;
                    guard.status.error = Some(err);
                    guard.publish_status();
                }
                guard.status.clone()
            } else {
                let audio_active = initial_capture.is_some();

                let (prefix, is_still_current) = {
                    let guard = daemon.state.lock().unwrap();
                    (guard.prefix.clone(), guard.connect_gen == my_gen)
                };
                if !is_still_current {
                    let st = daemon.state.lock().unwrap().status.clone();
                    drop(initial_capture);
                    st
                } else {
                    gizlet_device::wifi_power_save::acquire_at(
                        &prefix,
                        &daemon.wifi_ps_run_dir,
                        gizlet_device::wifi_power_save::LeaseReason::Cast,
                        Some(std::process::id()),
                        daemon.wifi_ps_backend.as_ref(),
                    );
                    let mut guard = daemon.state.lock().unwrap();
                    if guard.connect_gen != my_gen {
                        let st = guard.status.clone();
                        drop(guard);
                        release_cast_wifi_ps(daemon, &prefix);
                        drop(initial_capture);
                        st
                    } else {
                        guard.wifi_ps_held = true;
                        guard.status.phase = CastPhase::Casting;
                        guard.status.mode = mode;
                        guard.status.device = Some(device.clone());
                        guard.status.audio_active = audio_active;
                        guard.status.error = None;
                        guard.publish_status();

                        let prefix = guard.prefix.clone();
                        let stop = Arc::new(AtomicBool::new(false));
                        let desired_audio_mode = Arc::new(AtomicU8::new(encode_audio_mode(effective_audio_mode)));
                        let worker_stop = stop.clone();
                        let worker_mode = desired_audio_mode.clone();
                        let worker_daemon = daemon.clone();
                        let handle = std::thread::spawn(move || {
                            stream_supervisor(
                                prefix,
                                device,
                                mode,
                                session,
                                initial_capture,
                                quality,
                                my_gen,
                                worker_stop,
                                worker_mode,
                                worker_daemon,
                            );
                        });
                        guard.active = Some(ActiveStream {
                            stop,
                            desired_audio_mode,
                            handle: Some(handle),
                        });
                        return Ok(guard.status.clone());
                    }
                }
            }
        }
    };
    session.teardown();
    if let Some(err) = audio_open_err {
        Err(err)
    } else {
        Ok(stale_status)
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_supervisor(
    prefix: PathBuf,
    device: CastDevice,
    mode: CastMode,
    initial_session: airplay::AirPlaySession,
    initial_capture: Option<CastAudioCapture>,
    quality: CastQuality,
    my_gen: u64,
    stop: Arc<AtomicBool>,
    desired_audio_mode: Arc<AtomicU8>,
    daemon: Arc<Daemon>,
) {
    #[cfg(unix)]
    let osd_mirror = if mode == CastMode::Screen {
        match gizlet_device::osd_mirror::OsdMirrorHost::create(&prefix) {
            Ok(host) => Some(Arc::new(host)),
            Err(e) => {
                eprintln!("gizlet-castd: OSD mirror unavailable ({e}), continuing without OSD overlay");
                None
            }
        }
    } else {
        None
    };

    let mut current = Some((initial_session, initial_capture));
    let mut attempt = 0usize;

    while !stop.load(Ordering::Relaxed) {
        let (session, capture) = match current.take() {
            Some(pair) => pair,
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
                let with_audio = audio::audio_supported();
                let (w, h) = quality.dimensions();
                let initial_vol = if mode == CastMode::Audio {
                    current_volume_level()
                } else {
                    1.0
                };
                match airplay::connect_with_mode(&prefix, &device, mode, with_audio, w, h, initial_vol) {
                    Ok(ConnectOutcome::Connected(mut s)) => {
                        let Some(_life) = try_lock_lifecycle(&daemon, &stop) else {
                            s.teardown();
                            return;
                        };
                        let audio_mode = {
                            let guard = daemon.state.lock().unwrap();
                            if guard.connect_gen != my_gen || stop.load(Ordering::Relaxed) {
                                drop(guard);
                                s.teardown();
                                return;
                            }
                            match mode {
                                CastMode::Screen => guard.status.audio_mode,
                                CastMode::Audio => CastAudioMode::TvOnly,
                            }
                        };
                        let reconnected_cap = open_audio_capture(s.has_audio(), audio_mode);
                        let new_audio = reconnected_cap.is_some();
                        if mode == CastMode::Audio && !new_audio {
                            s.teardown();
                            attempt += 1;
                            if attempt > MAX_RECONNECTS {
                                let mut guard = daemon.state.lock().unwrap();
                                if guard.connect_gen != my_gen {
                                    return;
                                }
                                guard.status.phase = CastPhase::Error;
                                guard.status.error = Some("PipeWire audio capture unavailable".into());
                                guard.status.audio_active = false;
                                guard.publish_status();
                                break;
                            }
                            continue;
                        }
                        {
                            let mut guard = daemon.state.lock().unwrap();
                            if guard.connect_gen != my_gen || stop.load(Ordering::Relaxed) {
                                drop(guard);
                                drop(reconnected_cap);
                                s.teardown();
                                return;
                            }
                            guard.status.phase = CastPhase::Casting;
                            guard.status.audio_active = new_audio;
                            guard.publish_status();
                        }
                        (s, reconnected_cap)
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

        let run_err = run_one_session(
            session,
            capture,
            quality,
            stop.clone(),
            desired_audio_mode.clone(),
            #[cfg(unix)]
            osd_mirror.clone(),
        );
        if stop.load(Ordering::Relaxed) {
            break;
        }
        attempt += 1;
        eprintln!(
            "gizlet-castd: session interrupted ({:?}), reconnect attempt {attempt}/{MAX_RECONNECTS}",
            run_err
        );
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

    let Some(_life) = try_lock_lifecycle(&daemon, &stop) else {
        return;
    };
    let wifi_ps_held = {
        let mut guard = daemon.state.lock().unwrap();
        if guard.connect_gen != my_gen {
            return;
        }
        guard.active = None;
        let held = std::mem::take(&mut guard.wifi_ps_held);
        if guard.status.phase != CastPhase::Error {
            guard.status.phase = CastPhase::Idle;
            guard.status.mode = CastMode::Screen;
            guard.status.device = None;
        }
        guard.status.audio_active = false;
        guard.publish_status();
        held
    };
    if wifi_ps_held {
        release_cast_wifi_ps(&daemon, &prefix);
    }
}

fn run_one_session(
    mut session: airplay::AirPlaySession,
    audio_capture: Option<CastAudioCapture>,
    quality: CastQuality,
    outer_stop: Arc<AtomicBool>,
    desired_audio_mode: Arc<AtomicU8>,
    #[cfg(unix)] osd_mirror: Option<Arc<gizlet_device::osd_mirror::OsdMirrorHost>>,
) -> Result<(), String> {
    let mode = session.mode();
    let supports_remote_volume = mode == CastMode::Audio && session.supports_remote_volume();
    let initial_sent_level = session.initial_volume_level();
    let session_stop = Arc::new(AtomicBool::new(false));
    let audio_sender = session.take_audio_sender();
    let session_arc = Arc::new(Mutex::new(session));
    let audio_err = Arc::new(Mutex::new(None::<String>));

    #[cfg(target_os = "linux")]
    let audio_handle = match (audio_sender, audio_capture) {
        (Some(mut tx), Some(mut cap)) => {
            let astop = session_stop.clone();
            let ostop = outer_stop.clone();
            let asess = session_arc.clone();
            let aerr = audio_err.clone();
            Some(std::thread::spawn(move || {
                let mut vol = audio::SystemVolumeTracker::new();
                let mut level = vol.read_level();
                let mut last_sent_level = initial_sent_level;
                let mut use_remote_vol = supports_remote_volume;
                // Reconcile immediately on the first iteration if the active volume source
                // shifted once `gizlet_cast_sink` opened.
                let mut last_vol_poll: Option<Instant> = None;
                let mut send_failures = 0u32;
                let mut pcm = [0u8; alac::PCM_BYTES_PER_PACKET];
                while !astop.load(Ordering::Relaxed) && !ostop.load(Ordering::Relaxed) {
                    if mode == CastMode::Screen {
                        let wanted = decode_audio_mode(desired_audio_mode.load(Ordering::Acquire));
                        if wanted != cap.mode() {
                            drop(cap);
                            match CastAudioCapture::open(wanted) {
                                Ok(next_cap) => cap = next_cap,
                                Err(e) => {
                                    eprintln!("gizlet-castd: failed to switch PipeWire capture mode: {e}");
                                    break;
                                }
                            }
                        }
                    }
                    if last_vol_poll.is_none_or(|t| t.elapsed() >= Duration::from_millis(150)) {
                        level = vol.read_level();
                        last_vol_poll = Some(Instant::now());
                        if use_remote_vol
                            && ((level - last_sent_level).abs() >= 0.005
                                || (level <= 0.0) != (last_sent_level <= 0.0))
                        {
                            match asess.lock().unwrap().set_volume(level) {
                                Ok(()) => last_sent_level = level,
                                Err(e) => {
                                    eprintln!("gizlet-castd: remote AirPlay volume failed ({e}), falling back to PCM gain");
                                    use_remote_vol = false;
                                }
                            }
                        }
                    }
                    match cap.read_frames(&mut pcm, alac::FRAMES_PER_PACKET, &astop) {
                        Ok(n) if n == alac::FRAMES_PER_PACKET => {
                            if use_remote_vol {
                                if level <= 0.0 {
                                    pcm.fill(0);
                                }
                            } else {
                                audio::scale_pcm_s16le(&mut pcm, audio::volume_level_to_gain(level));
                            }
                            match tx.send_pcm(&pcm) {
                                Ok(()) => send_failures = 0,
                                Err(e) => {
                                    send_failures += 1;
                                    if mode == CastMode::Audio && send_failures >= 25 {
                                        *aerr.lock().unwrap() = Some(e);
                                        astop.store(true, Ordering::Relaxed);
                                        break;
                                    }
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
            }))
        }
        _ => None,
    };
    #[cfg(not(target_os = "linux"))]
    let _ = (audio_sender, audio_capture, desired_audio_mode, supports_remote_volume, initial_sent_level);

    // Keepalive thread: POST /feedback every 2 s (or OPTIONS every 15 s on classic RAOP).
    let ka_session = session_arc.clone();
    let ka_stop = session_stop.clone();
    let ka_outer = outer_stop.clone();
    let ka_err = Arc::new(Mutex::new(None::<String>));
    let ka_err_w = ka_err.clone();
    let ka_handle = std::thread::spawn(move || {
        let mut last = Instant::now();
        while !ka_stop.load(Ordering::Relaxed) && !ka_outer.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
            let interval = ka_session.lock().unwrap().keepalive_interval();
            if last.elapsed() >= interval {
                last = Instant::now();
                let res = ka_session.lock().unwrap().keepalive();
                if let Err(e) = res {
                    eprintln!("gizlet-castd: keepalive failed: {e}");
                    *ka_err_w.lock().unwrap() = Some(e);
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

    let video_err = Arc::new(Mutex::new(None::<String>));
    let cap_res: Result<(), String> = match mode {
        CastMode::Screen => {
            let (w, h) = quality.dimensions();
            let fps = quality.fps();
            let kbps = quality.kbps();
            #[cfg(target_os = "linux")]
            {
                let vs = session_arc.clone();
                let verr = video_err.clone();
                crate::capture::linux::stream_h264(
                    w,
                    h,
                    fps,
                    kbps,
                    session_stop.clone(),
                    osd_mirror,
                    move |au| {
                        let res = vs.lock().unwrap().send_video_au(au);
                        if let Err(e) = res {
                            *verr.lock().unwrap() = Some(e);
                            false
                        } else {
                            true
                        }
                    },
                )
            }
            #[cfg(not(target_os = "linux"))]
            {
                #[cfg(unix)]
                let _ = &osd_mirror;
                let _ = (w, h, fps, kbps);
                while !session_stop.load(Ordering::Relaxed) && !outer_stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(())
            }
        }
        CastMode::Audio => {
            #[cfg(unix)]
            let _ = &osd_mirror;
            // Audio-only mode skips DRM capture & H.264 encoding completely.
            while !session_stop.load(Ordering::Relaxed) && !outer_stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        }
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
    if let Some(e) = audio_err.lock().unwrap().take() {
        return Err(e);
    }
    if let Some(e) = ka_err.lock().unwrap().take() {
        return Err(e);
    }
    cap_res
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
    use gizlet_device::cast_status::CastProtocol;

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
            let _guard = worker_daemon.state.lock().unwrap();
        });
        {
            let mut guard = daemon.state.lock().unwrap();
            guard.status.phase = CastPhase::Casting;
            guard.active = Some(ActiveStream {
                stop,
                desired_audio_mode: Arc::new(AtomicU8::new(encode_audio_mode(CastAudioMode::TvOnly))),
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

        let updated = CastConfig {
            quality: CastQuality::Standard,
            audio_mode: CastAudioMode::Both,
        };
        updated.save(&dir).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        let dev = CastDevice {
            id: "dead".into(),
            name: "Dead TV".into(),
            address: "127.0.0.1".into(),
            port: dead_port,
            raop_port: None,
            model: String::new(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: 0,
            raop_encryption: 0,
            acl_restricted: false,
        };
        let _ = start_connect(dev, CastMode::Screen, &daemon);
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

    #[test]
    fn set_options_updates_live_audio_mode_without_restarting_stream() {
        let dir = std::env::temp_dir().join(format!("gizlet-castd-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let daemon = Daemon::new(dir.clone());
        let mode_flag = Arc::new(AtomicU8::new(encode_audio_mode(CastAudioMode::TvOnly)));
        {
            let mut guard = daemon.state.lock().unwrap();
            guard.status.phase = CastPhase::Casting;
            guard.status.audio_active = true;
            guard.active = Some(ActiveStream {
                stop: Arc::new(AtomicBool::new(false)),
                desired_audio_mode: Arc::clone(&mode_flag),
                handle: None,
            });
        }
        let resp = dispatch(
            CastRequest::SetOptions {
                quality: None,
                audio_mode: Some(CastAudioMode::Both),
            },
            &daemon,
        );
        match resp {
            CastResponse::Status(st) => assert_eq!(st.audio_mode, CastAudioMode::Both),
            other => panic!("unexpected response: {other:?}"),
        }
        assert_eq!(
            decode_audio_mode(mode_flag.load(Ordering::Acquire)),
            CastAudioMode::Both
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_only_mode_survives_backlight_off_and_ignores_screen_option_restarts() {
        let screen_status = CastStatus {
            phase: CastPhase::Casting,
            mode: CastMode::Screen,
            ..CastStatus::default()
        };
        assert!(should_disconnect_on_power_event(&screen_status, false, true));
        assert!(should_disconnect_on_power_event(&screen_status, true, false));

        let audio_status = CastStatus {
            phase: CastPhase::Casting,
            mode: CastMode::Audio,
            ..CastStatus::default()
        };
        assert!(!should_disconnect_on_power_event(&audio_status, false, true));
        assert!(should_disconnect_on_power_event(&audio_status, true, false));

        // Changing Display quality / audio_mode while streaming AirPlay Audio must
        // persist the Display preference without touching the active Audio session.
        let dir = std::env::temp_dir().join(format!("gizlet-castd-audio-opt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let daemon = Daemon::new(dir.clone());
        let mode_flag = Arc::new(AtomicU8::new(encode_audio_mode(CastAudioMode::TvOnly)));
        {
            let mut guard = daemon.state.lock().unwrap();
            guard.status.phase = CastPhase::Casting;
            guard.status.mode = CastMode::Audio;
            guard.status.audio_active = true;
            guard.active = Some(ActiveStream {
                stop: Arc::new(AtomicBool::new(false)),
                desired_audio_mode: Arc::clone(&mode_flag),
                handle: None,
            });
        }
        let resp = dispatch(
            CastRequest::SetOptions {
                quality: Some(CastQuality::Standard),
                audio_mode: Some(CastAudioMode::Both),
            },
            &daemon,
        );
        match resp {
            CastResponse::Status(st) => {
                assert_eq!(st.mode, CastMode::Audio);
                assert_eq!(st.phase, CastPhase::Casting);
                assert_eq!(st.quality, CastQuality::Standard);
            }
            other => panic!("unexpected response: {other:?}"),
        }
        assert_eq!(
            decode_audio_mode(mode_flag.load(Ordering::Acquire)),
            CastAudioMode::TvOnly,
            "audio-only session must stay exclusive on gizlet_cast_sink"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_active_respects_user_pref_and_active_lan_lease() {
        use gizlet_device::wifi_power_save::{self, ApplyOutcome, Backend, LeaseReason};

        #[derive(Default)]
        struct RecordingBackend {
            calls: Mutex<Vec<bool>>,
        }
        impl Backend for RecordingBackend {
            fn apply(&self, enabled: bool) -> ApplyOutcome {
                self.calls.lock().unwrap().push(enabled);
                ApplyOutcome::Applied
            }
        }

        let dir = std::env::temp_dir().join(format!("gizlet-castd-wifi-ps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let prefix = dir.join("prefix");
        let run_dir = dir.join("run");
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();
        let backend = Arc::new(RecordingBackend::default());
        let daemon = Daemon::with_wifi_ps(
            prefix.clone(),
            run_dir.clone(),
            backend.clone(),
            Arc::new(|| false),
        );

        // User pref = off: stopping Cast must NOT force power save back on.
        wifi_power_save::save(&prefix, false).unwrap();
        wifi_power_save::acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), backend.as_ref());
        {
            let mut g = daemon.state.lock().unwrap();
            g.wifi_ps_held = true;
            g.status.phase = CastPhase::Casting;
        }
        stop_active(&daemon);
        assert_eq!(backend.calls.lock().unwrap().last().copied(), Some(false));
        assert!(!wifi_power_save::is_reason_active_at(&prefix, &run_dir, LeaseReason::Cast));

        // User pref = on, LAN active: stopping Cast keeps power save off.
        wifi_power_save::save(&prefix, true).unwrap();
        wifi_power_save::acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), backend.as_ref());
        wifi_power_save::acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, backend.as_ref());
        {
            let mut g = daemon.state.lock().unwrap();
            g.wifi_ps_held = true;
            g.status.phase = CastPhase::Casting;
        }
        stop_active(&daemon);
        assert_eq!(backend.calls.lock().unwrap().last().copied(), Some(false));
        assert_eq!(
            wifi_power_save::state_at(&prefix, &run_dir).active_reasons,
            vec![LeaseReason::Lan]
        );

        // User pref = on, LAN stopped externally (probe returns idle): stopping Cast prunes LAN and restores on.
        let daemon_idle_lan = Daemon::with_wifi_ps(
            prefix.clone(),
            run_dir.clone(),
            backend.clone(),
            Arc::new(|| true),
        );
        wifi_power_save::acquire_at(&prefix, &run_dir, LeaseReason::Cast, Some(std::process::id()), backend.as_ref());
        {
            let mut g = daemon_idle_lan.state.lock().unwrap();
            g.wifi_ps_held = true;
            g.status.phase = CastPhase::Casting;
        }
        stop_active(&daemon_idle_lan);
        assert_eq!(backend.calls.lock().unwrap().last().copied(), Some(true));
        assert!(wifi_power_save::state_at(&prefix, &run_dir).active_reasons.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
