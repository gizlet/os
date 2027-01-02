//! The system UI service's loop: one thread polls the two sockets, every input
//! device and gizlet-power, and a second (in `volume_keys`) draws on the
//! overlay. See [`super`] and the Launcher's README, "Background audio" and
//! "System menu".

use super::download::{self, Step};
use super::draw::Renderer;
use super::inhibit::InhibitBridge;
use super::launch::{self, LaunchRenderer, ReadyAction, ReadyDetector, VisualPhase};
use super::menu::{self, Action, Context, Input, Menu};
use gizlet_base::network::BootInstant;
use gizlet_base::parental::Parental;
use gizlet_base::{paths, profiles, settings, BgWriter};
use gizlet_device::audio_tuning::AudioTuning;
use gizlet_device::audio_volume::{self, AudioVolume, VolumeLevel};
use gizlet_device::backlight::Backlight;
use gizlet_device::device_levels::{self, AudioVolumeStore, LevelPersister, SavedVolume};
use gizlet_device::drm_capture::{CaptureError, CapturedFrame};
use gizlet_device::fn_debounce::{FnDebounce, FnEdge};
use gizlet_device::osd::{Canvas, Layout as OsdLayout, VolumeOsd};
use gizlet_device::pipewire::{self, SinkKind};
use gizlet_device::rgb_leds::{RgbLedConfig, RgbLedWorker};
use gizlet_device::volume_keys::{
    self, Applied, AudioTarget, Feedback, JackSwitch, KeyAction, OsdController, SysCmd, VolumeState,
};
use gizlet_device_input::{InputConfig, Pad, Raw};
use gizlet_packages::apps;
use gizlet_session::handoff::DESKTOP_PRESSURE;
use gizlet_session::system_ui::avrcp::{self, Player, Request};
use gizlet_session::system_ui::proto::{AppLine, Command, Commands, ControlLine, Lines, LINE_MAX};
use gizlet_session::system_ui::sessions::{Conn, Effect, Sessions, Source};
use gizlet_session::system_ui::{self as sys, BACKGROUND_FILE, BACKGROUND_IDLE_LIMIT_SECS, HANDOFF_TIMEOUT_MS};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long after starting the menu is drawn once ahead ([`Service::warm_menu`]).
const WARM_AFTER: Duration = Duration::from_secs(3);
/// Maximum lifetime of a 0 ms pre-captured frame waiting for double-tap commit or menu open.
const PRE_CAPTURE_TTL: Duration = Duration::from_secs(3);
/// How long after starting, and after losing the system bus, the AVRCP player connects.
const AVRCP_AFTER: Duration = Duration::from_secs(2);
const AVRCP_RETRY: Duration = Duration::from_secs(30);

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const EV_SW: u16 = 5;
const SW_HEADPHONE_INSERT: u16 = 2;
/// FN on the R36 family, and a gamepad's Guide button.
const BTN_MODE: u16 = 0x13c;
/// A controller's Guide button over Bluetooth (Xbox), which is Home as BTN_MODE is.
const KEY_HOMEPAGE: u16 = 172;
const KEY_A: u16 = 30;
const KEY_MUTE: u16 = 113;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const BUS_USB: u16 = 0x03;
const KEY_NEXTSONG: u16 = 163;
const KEY_PLAYPAUSE: u16 = 164;
const KEY_PREVIOUSSONG: u16 = 165;
const KEY_STOPCD: u16 = 166;
const KEY_PLAYCD: u16 = 200;
const KEY_PAUSECD: u16 = 201;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const ABS_Z: u16 = 2;
const ABS_RX: u16 = 3;
const ABS_RY: u16 = 4;
const ABS_RZ: u16 = 5;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const ABS_COUNT: usize = 0x40;
const KEY_BYTES: usize = 0x300 / 8;

/// How long a direction is held before it repeats, then how often.
const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(110);
/// How long the menu stays up without a press: it holds the screen awake.
const MENU_IDLE: Duration = Duration::from_secs(60);
/// The longest `make-room` waits for the app it stopped: the scope's stop
/// timeout (`TimeoutStopSec=3`), then SIGKILL.
const MAKE_ROOM_WAIT: Duration = Duration::from_millis(4000);
/// How often FN is looked for in the controllers' key state ([`Service::probe_home`]).
const PROBE_EVERY: Duration = Duration::from_millis(40);
/// How far a stick goes before it counts as a direction in the menu.
const STICK_DIRECTION: f32 = 0.6;
/// The most an output buffer may hold before the other side counts as stuck.
const OUT_MAX: usize = 256 * 1024;
/// How often devices are looked for and the sound route checked.
const TICK: Duration = Duration::from_secs(1);
/// Maximum 1-second tick retries for early-boot backlight / ALSA restoration
/// before giving up on headless hardware without backlight or sound devices.
const BOOT_RESTORE_MAX_ATTEMPTS: u8 = 15;

/// `_IOC(dir, 'E', nr, size)` for evdev.
const fn ioc(dir: u64, nr: u64, size: u64) -> libc::c_ulong {
    ((dir << 30) | (size << 16) | ((b'E' as u64) << 8) | nr) as libc::c_ulong
}
const EVIOCGRAB: libc::c_ulong = ioc(1, 0x90, 4);
const EVIOCGKEY: libc::c_ulong = ioc(2, 0x18, KEY_BYTES as u64);
const fn eviocgbit(ev: u64, len: u64) -> libc::c_ulong {
    ioc(2, 0x20 + ev, len)
}
const fn eviocgabs(abs: u64) -> libc::c_ulong {
    ioc(2, 0x40 + abs, std::mem::size_of::<libc::input_absinfo>() as u64)
}
const EVIOCGID: libc::c_ulong = ioc(2, 0x02, 8);
const EVIOCGNAME: libc::c_ulong = ioc(2, 0x06, 64);
/// Udev symlink naming each board's dedicated volume-key input device.
const VOLUME_KEYS_LINK: &str = "/dev/input/gizlet-volume-keys";

fn resolve_volume_device(explicit: Option<&Path>, link: &Path) -> Option<PathBuf> {
    explicit.or(Some(link)).and_then(|p| fs::canonicalize(p).ok())
}

fn is_dedicated_volume_device(name: &str, canonical: Option<&Path>, volume_device: Option<&Path>) -> bool {
    matches!(name, "gpio-keys-vol" | "gpio-keys-volume")
        || volume_device.is_some_and(|v| canonical == Some(v))
}

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Release);
}

fn install_shutdown_signals() {
    SHUTDOWN_REQUESTED.store(false, Ordering::Release);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_shutdown_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        // Leave SA_RESTART clear so poll() wakes immediately with EINTR on SIGTERM/SIGINT.
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

/// Runs the service until it is stopped. VOLUME_DEVICE is the volume keys'
/// event node when an older base system names it; otherwise the udev symlink
/// `/dev/input/gizlet-volume-keys` (or `gpio-keys-vol` / `gpio-keys-volume`)
/// is used.
pub fn run(volume_device: Option<&str>) -> io::Result<()> {
    install_shutdown_signals();
    let control_path = sys::control_socket();
    if UnixStream::connect(&control_path).is_ok() {
        eprintln!("system ui: already running");
        return Ok(());
    }
    let app_path = sys::app_socket();
    let app_listener = listen(&app_path, 0o666)?;
    let control_listener = listen(&control_path, 0o600)?;
    let mut service = Service::new(app_listener, control_listener, volume_device.map(PathBuf::from));
    println!("system ui: listening on {} and {}", app_path.display(), control_path.display());
    service.run()
}

fn listen(path: &Path, mode: u32) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let _ = fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Lines out to a peer, written as the socket takes them.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    /// False when the peer stopped reading or is gone.
    fn send(&mut self, stream: &mut UnixStream, line: &str) -> bool {
        if line.len() + 1 > LINE_MAX && !line.starts_with("sessions ") {
            return true;
        }
        self.0.extend_from_slice(line.as_bytes());
        self.0.push(b'\n');
        self.0.len() <= OUT_MAX && self.flush(stream)
    }

    fn flush(&mut self, stream: &mut UnixStream) -> bool {
        while !self.0.is_empty() {
            match stream.write(&self.0) {
                Ok(0) => return false,
                Ok(n) => {
                    self.0.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }
}

/// Reads what arrived on STREAM: the complete lines, and whether it is still open. The lines that
/// came before the other end hung up are still its own to act on: a program may say one thing and
/// go, as `gizlet host media` does.
fn read_lines(stream: &mut UnixStream, lines: &mut Lines) -> (Vec<String>, bool) {
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return (got, false),
            Ok(n) => got.extend(lines.push(&buf[..n])),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return (got, true),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return (got, false),
        }
    }
}

/// A connection on `app.sock`.
struct AppConn {
    stream: UnixStream,
    lines: Lines,
    out: Out,
    /// The app or service it belongs to; `None` for other programs (the
    /// Launcher's own raylib), which only hear focus.
    id: Option<String>,
    source: Source,
    /// The process at the other end, to know it later if not now.
    pid: Option<u32>,
    /// The peer's UID from `SO_PEERCRED`, used to verify cover art path access.
    uid: u32,
    other_audio: Option<bool>,
}

/// A connection on `system-ui.sock`.
struct ControlConn {
    stream: UnixStream,
    lines: Lines,
    out: Out,
    /// Wants `sessions` lines.
    watch: bool,
    /// The app this `gizlet run` supervises, its PID, and when it said so (for nesting order).
    supervises: Option<(String, u32, u64)>,
    /// What it supervises is the profile's launcher (`launcher ID PID` or `desktop-launcher ID PID`),
    /// in place of the built-in home.
    launcher: bool,
    /// What it supervises is a guarded Linux desktop session (`desktop` or `desktop-launcher`).
    desktop: bool,
}

/// An app in the background.
#[derive(Clone, Debug, PartialEq)]
struct Background {
    id: String,
    pid: u32,
    idle_since: Option<Instant>,
}

/// A hand-off waiting for the app's answer.
enum Handoff {
    /// The app was asked to go to the background for the supervisor on `control`.
    ToBackground { id: String, pid: u32, app: Conn, control: u64, deadline: Instant },
    /// The app was asked to come forward for the supervisor on `control`.
    ToForeground { id: String, pid: u32, app: Conn, control: u64, deadline: Instant },
}

struct ScreenshotTask {
    frame: CapturedFrame,
    profile_dir: PathBuf,
    app_id: Option<String>,
    app_label: Option<String>,
}

struct ScreenshotDone {
    app_label: Option<String>,
    res: Result<gizlet_screenshots::ScreenshotEntry, String>,
}

struct ScreenshotWorker {
    tx: mpsc::SyncSender<ScreenshotTask>,
    rx: mpsc::Receiver<ScreenshotDone>,
    notify_fd: Arc<std::os::fd::OwnedFd>,
}

impl ScreenshotWorker {
    fn spawn() -> Option<Self> {
        use std::os::fd::FromRawFd;
        let raw_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if raw_fd < 0 {
            return None;
        }
        let notify_fd = Arc::new(unsafe { std::os::fd::OwnedFd::from_raw_fd(raw_fd) });
        let worker_notify = Arc::clone(&notify_fd);
        let (tx, task_rx) = mpsc::sync_channel::<ScreenshotTask>(2);
        let (res_tx, rx) = mpsc::channel::<ScreenshotDone>();
        std::thread::Builder::new()
            .name("gizlet-shot-save".into())
            .spawn(move || {
                while let Ok(task) = task_rx.recv() {
                    let res = gizlet_screenshots::save_captured_frame(
                        &task.profile_dir,
                        task.app_id.as_deref(),
                        &task.frame,
                    );
                    let _ = res_tx.send(ScreenshotDone { app_label: task.app_label, res });
                    let one = 1u64.to_ne_bytes();
                    let _ = unsafe { libc::write(worker_notify.as_raw_fd(), one.as_ptr().cast(), one.len()) };
                }
            })
            .ok()?;
        Some(Self { tx, rx, notify_fd })
    }

    fn drain_notify(&self) {
        let mut buf = [0u8; 8];
        let _ = unsafe { libc::read(self.notify_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    }
}

/// The FN menu while it is up.
struct OpenMenu {
    menu: Menu,
    ctx: Context,
    downloads: download::Watch,
    select_first: bool,
    /// Clean 0 ms DRM frame captured right before the menu opened (dropped on close if unused).
    frozen_frame: Option<CapturedFrame>,
    /// While the menu has the controls, gizlet-power sees none of their use:
    /// this connection holds its `awake` lease, so the screen neither dims
    /// nor sleeps under the menu. Closing the menu closes it, which lets go.
    _awake: Option<UnixStream>,
    /// The last press in the menu (boottime so suspend counts toward idle timeout).
    used_at: BootInstant,
}

/// Restarting or powering off from the menu.
struct Shutdown {
    power: menu::Power,
    /// When to stop waiting for the apps in front to end.
    deadline: Instant,
    /// `systemctl reboot` or `poweroff` running: whether it took the request.
    done: Option<mpsc::Receiver<bool>>,
    /// systemd took it: the menu stays up, saying so, until the device goes down.
    accepted: bool,
}

/// How long the apps in front get to end (and save) before restarting or powering off.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// Active app-launch loading animation + bouncing proton mini-game on `/dev/gizlet-osd`.
struct LaunchSession {
    renderer: LaunchRenderer,
    detector: ReadyDetector,
    phase: VisualPhase,
    started_at: Instant,
    phase_at: Instant,
    last_step: Instant,
    next_frame_at: Instant,
    last_drm_poll: Instant,
    drm_probe_attempted: bool,
    /// Holds gizlet-power's `awake` lease while loading so the screen never dims mid-launch.
    _awake: Option<UnixStream>,
}

/// One input device.
struct Device {
    file: File,
    path: PathBuf,
    is_vpad: bool,
    gamepad: bool,
    keyboard: bool,
    switch: bool,
    volume: bool,
    dedicated_volume: bool,
    abs: Vec<(u16, i32, i32)>,
    pad: Pad,
    keys: u128,
    /// The buttons and keys that went down since the menu last looked, held or not by now: a
    /// press and its release read together, behind a slow frame, still count.
    tapped: Pad,
    tapped_keys: u128,
    grabbed: bool,
    /// It has Home: `Some(true)` when its KEY_HOMEPAGE is Home too, as on a
    /// controller but not on a keyboard.
    home: Option<bool>,
    /// Bitmask of Home keys currently down (bit 0 = BTN_MODE, bit 1 = KEY_HOMEPAGE).
    home_mask: u8,
    /// Home was down in the key state at the last probe.
    probe_down: bool,
    /// A second handle on the device, only to ask which keys are down:
    /// `EVIOCGKEY` drops the asker's own key events not read yet.
    probe: Option<File>,
    /// Its axes when the service grabbed it.
    seen: Vec<(u16, i32)>,
    /// The keys down when the service grabbed it.
    held_at_grab: Vec<u16>,
    /// Home presses the service sent itself on letting go, not to act on.
    skip_home: u8,
    /// Paired Home releases matching consumed `skip_home` replays.
    skip_home_release: u8,
}

/// What the input devices asked for in one read.
#[derive(Default)]
struct Events {
    /// Raw Home press seen in the evdev stream (kept truthful for `probe_home`
    /// so suppressed bounces never look like an app `EVIOCGRAB` swallowing FN).
    fn_pressed: bool,
    /// Ordered Home press/release edges for post-release debounce filtering.
    fn_edges: Vec<FnEdge>,
    volume: Vec<KeyAction>,
    media: Vec<u16>,
    jack: Option<bool>,
    changed: bool,
}

struct Service {
    app_listener: UnixListener,
    control_listener: UnixListener,
    apps: HashMap<Conn, AppConn>,
    controls: HashMap<u64, ControlConn>,
    next_conn: u64,
    sessions: Sessions,
    background: Option<Background>,
    handoff: Option<Handoff>,
    /// `make-room` answers waiting for the app they stopped to be gone:
    /// (control connection, ID, PID, when to answer anyway).
    making_room: Vec<(u64, String, u32, Instant)>,
    kids: bool,
    volumes: Volumes,
    power: Power,
    screen_off: bool,
    output: OutputWatch,
    devices: Vec<Device>,
    volume_device: Option<PathBuf>,
    devices_scanned: Option<(Instant, Option<std::time::SystemTime>)>,
    config: InputConfig,
    menu: Option<OpenMenu>,
    launch: Option<LaunchSession>,
    launch_held: [bool; 7],
    drm_probe: Option<launch::drm::DrmProbe>,
    download_switch: Option<download::Switch>,
    /// Restarting or powering off from the menu, once the person said yes.
    shutdown: Option<Shutdown>,
    held: [bool; 7],
    repeat_at: Option<Instant>,
    ungrab: bool,
    inputd_suspend: Option<gizlet_controllers::inputd::InputdSuspendLease>,
    osd: Option<OsdController>,
    renderer: Renderer,
    /// The last two frames given to the overlay; the older is free to draw on again.
    canvases: VecDeque<Arc<Canvas>>,
    /// A host warning does not pause input or wait for the desktop panel.
    desktop_warning: Option<&'static str>,
    desktop_check: Instant,
    /// When to draw the menu once unseen, so its first opening is quick.
    warm_at: Option<Instant>,
    /// When to look for FN in the controllers' key state next.
    probe_at: Instant,
    /// Post-release debounce filter preventing physical FN bounce from
    /// immediately toggling the OSD menu open and closed.
    fn_debounce: FnDebounce,
    /// The player Bluetooth devices control and show, once on the system bus.
    avrcp: Option<Player>,
    /// When to connect it next.
    avrcp_at: Instant,
    /// Bridges `systemd-logind` `BlockInhibited` locks to `gizlet-power`.
    inhibit: InhibitBridge,
    volume_state: VolumeState,
    mixer: Option<AudioVolume>,
    backlight: Option<Backlight>,
    jack: JackSwitch,
    feedback: Option<Feedback>,
    /// Where the Launcher's volume slider sends `U`, `D` and `M` (and `inputd` sends `P`/`S`).
    volume_commands: Option<std::os::unix::net::UnixDatagram>,
    /// 0 ms pre-captured frame waiting for double-tap FN commit or FN menu open.
    pre_capture: Option<(Instant, CapturedFrame)>,
    /// Bounded background PNG encoder/saver waking `poll()` via `eventfd`.
    screenshot_worker: Option<ScreenshotWorker>,
    bg_writer: Arc<BgWriter>,
    persister: LevelPersister,
    pending_boot_brightness: Option<u8>,
    pending_boot_volume: Option<SavedVolume>,
    pending_boot_line_out: bool,
    boot_restore_attempts: u8,
    audio_tuning: AudioTuning,
    rgb_config: RgbLedConfig,
    rgb_leds: Option<RgbLedWorker>,
    last_tick: Instant,
    dirty: bool,
    published: String,
}

impl Service {
    fn new(app_listener: UnixListener, control_listener: UnixListener, volume_device: Option<PathBuf>) -> Service {
        let prefix = paths::prefix();
        let bg_writer = Arc::new(BgWriter::start());
        let persister = LevelPersister::new(prefix.clone(), Arc::clone(&bg_writer));
        let pending_boot_brightness = if device_levels::brightness_stamp_path(&prefix).exists() {
            None
        } else {
            device_levels::load_brightness(&prefix)
        };
        let mut jack = JackSwitch::default();
        let initial_headphones = jack.headphones_inserted();
        let volume_store = AudioVolumeStore::load(&prefix);
        let saved_onboard = volume_store.onboard_for(initial_headphones);
        let volume_stamped = device_levels::volume_stamp_path(&prefix).exists();
        let pending_boot_volume = if volume_stamped { None } else { saved_onboard };
        let audio_tuning = AudioTuning::load(&prefix);
        let mut power = Power::default();
        let initial_screen_off = power.connect_and_probe_screen_off();
        let rgb_config = RgbLedConfig::load(&RgbLedConfig::path());
        let rgb_leds = RgbLedWorker::spawn(rgb_config, initial_screen_off);
        let mut service = Service {
            app_listener,
            control_listener,
            apps: HashMap::new(),
            controls: HashMap::new(),
            next_conn: 1,
            sessions: Sessions::default(),
            background: None,
            handoff: None,
            making_room: Vec::new(),
            kids: false,
            volumes: Volumes::load(),
            power,
            screen_off: initial_screen_off,
            output: OutputWatch::default(),
            devices: Vec::new(),
            volume_device,
            devices_scanned: None,
            config: input_config(),
            menu: None,
            launch: None,
            launch_held: [false; 7],
            drm_probe: None,
            download_switch: None,
            shutdown: None,
            held: [false; 7],
            repeat_at: None,
            ungrab: false,
            inputd_suspend: None,
            osd: OsdController::spawn(),
            renderer: Renderer::new(),
            canvases: VecDeque::new(),
            desktop_warning: None,
            desktop_check: Instant::now(),
            warm_at: Some(Instant::now() + WARM_AFTER),
            probe_at: Instant::now(),
            fn_debounce: FnDebounce::default(),
            avrcp: None,
            avrcp_at: Instant::now() + AVRCP_AFTER,
            inhibit: InhibitBridge::new(power_socket()),
            volume_state: VolumeState::default(),
            mixer: None,
            backlight: Backlight::detect().ok(),
            jack,
            feedback: Feedback::new().ok(),
            volume_commands: volume_keys::bind_cmd_socket(),
            pre_capture: None,
            screenshot_worker: ScreenshotWorker::spawn(),
            bg_writer,
            persister,
            pending_boot_brightness,
            pending_boot_volume,
            pending_boot_line_out: should_run_boot_line_out(volume_stamped),
            boot_restore_attempts: 0,
            audio_tuning,
            rgb_config,
            rgb_leds,
            last_tick: Instant::now() - TICK,
            dirty: true,
            published: String::new(),
        };
        let (initial_output, initial_nodes) = OutputWatch::probe_once();
        service.output.seed(initial_output.clone(), pipewire::OnboardNodes::default());
        match &initial_output {
            ActiveOutput::Usb { card, usbid, node_id, route, channels } => {
                if let Some(saved) = volume_store.usb(usbid) {
                    if service.mixer.is_none() {
                        service.mixer = AudioVolume::detect().ok();
                    }
                    if let Some(mixer) = service.mixer.as_mut() {
                        let _ = mixer.set_pipewire_route_or_node_level(
                            *node_id,
                            *route,
                            *channels,
                            saved.effective_level(),
                        );
                    }
                    hydrate_saved_mute(&mut service.volume_state, AudioTarget::usb_target(*card, usbid), saved);
                }
            }
            _ => {
                if let Some(saved) = saved_onboard {
                    service.hydrate_onboard_mute(saved);
                }
            }
        }
        service.try_restore_device_levels();
        if initial_nodes.any() && volume_stamped {
            if service.mixer.is_none() {
                service.mixer = AudioVolume::detect().ok();
            }
            if let Some(mixer) = service.mixer.as_mut() {
                mixer.ensure_onboard_unity();
                service.output.mark_unity_enforced(initial_nodes);
            }
            let headphones = service.jack.headphones_inserted();
            service.reconcile_onboard_jack(true, headphones);
        }
        service.kids = kids_profile();
        service.background = restore_background();
        if let Some(background) = &service.background {
            println!("system ui: {} is in the background (pid {})", background.id, background.pid);
        }
        service
    }

    fn hydrate_onboard_mute(&mut self, saved: SavedVolume) {
        if matches!(self.output.current(), ActiveOutput::Usb { .. }) {
            return;
        }
        let target = if self.jack.headphones_inserted() {
            AudioTarget::Headphone
        } else {
            AudioTarget::Speaker
        };
        hydrate_saved_mute(&mut self.volume_state, target, saved);
    }

    fn try_restore_device_levels(&mut self) {
        if self.pending_boot_brightness.is_none()
            && self.pending_boot_volume.is_none()
            && !self.pending_boot_line_out
        {
            return;
        }
        if self.boot_restore_attempts >= BOOT_RESTORE_MAX_ATTEMPTS {
            self.pending_boot_brightness = None;
            self.pending_boot_volume = None;
            self.pending_boot_line_out = false;
            return;
        }
        self.boot_restore_attempts = self.boot_restore_attempts.saturating_add(1);
        let prefix = paths::prefix();
        if let Some(percent) = self.pending_boot_brightness {
            let stamp = device_levels::brightness_stamp_path(&prefix);
            if stamp.exists() {
                self.pending_boot_brightness = None;
            } else {
                if self.backlight.is_none() {
                    self.backlight = Backlight::detect().ok();
                }
                if let Some(bl) = self.backlight.as_mut() {
                    if bl.set(f32::from(percent) / 100.0).is_ok() {
                        device_levels::mark_restored(&stamp);
                        self.pending_boot_brightness = None;
                    }
                }
            }
        }
        let vol_stamp = device_levels::volume_stamp_path(&prefix);
        if self.pending_boot_line_out && !should_run_boot_line_out(vol_stamp.exists()) {
            self.pending_boot_line_out = false;
        }
        if self.pending_boot_line_out {
            if self.mixer.is_none() {
                if let Ok(mut m) = AudioVolume::detect() {
                    m.set_tuning(self.audio_tuning);
                    self.mixer = Some(m);
                }
            }
            if let Some(mixer) = self.mixer.as_mut() {
                let headphones = self.jack.headphones_inserted();
                // Skip standalone Line Out ceiling calibration when
                // pending_boot_volume is about to apply an analog-first
                // Line Out + DAC split immediately below.
                let line_out_ok = if self.pending_boot_volume.is_some()
                    && mixer.uses_analog_first_line_out(headphones)
                {
                    true
                } else {
                    mixer.sync_line_out(headphones)
                };
                let headphone_ok = mixer.sync_headphone();
                if line_out_ok && headphone_ok {
                    self.pending_boot_line_out = false;
                }
            }
        }
        if let Some(saved) = self.pending_boot_volume {
            let headphones = self.jack.headphones_inserted();
            if vol_stamp.exists() {
                self.pending_boot_volume = None;
                self.pending_boot_line_out = false;
                // Another process (such as the Launcher OTA fallback) created
                // the restore stamp during startup: hydrate mute memory from
                // the store without rewriting hardware volume.
                if let Some(latest) = AudioVolumeStore::load(&prefix).onboard_for(headphones) {
                    self.hydrate_onboard_mute(latest);
                }
            } else {
                if self.mixer.is_none() {
                    if let Ok(mut m) = AudioVolume::detect() {
                        m.set_tuning(self.audio_tuning);
                        self.mixer = Some(m);
                    }
                }
                let restored = if let Some(mixer) = self.mixer.as_mut() {
                    mixer.set_onboard(saved.effective_level()).is_ok()
                } else {
                    audio_volume::set_onboard_volume(saved.effective_level()).is_ok()
                };
                if restored {
                    device_levels::mark_restored(&vol_stamp);
                    self.pending_boot_volume = None;
                    self.pending_boot_line_out = false;
                    self.hydrate_onboard_mute(saved);
                }
            }
        }
    }

    fn run(&mut self) -> io::Result<()> {
        loop {
            if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
                break;
            }
            self.scan_devices(false);
            let mut fds = Vec::new();
            fds.push(pollfd(self.app_listener.as_raw_fd()));
            fds.push(pollfd(self.control_listener.as_raw_fd()));
            let app_ids: Vec<Conn> = self.apps.keys().copied().collect();
            for id in &app_ids {
                let conn = &self.apps[id];
                fds.push(libc::pollfd {
                    fd: conn.stream.as_raw_fd(),
                    events: libc::POLLIN | if conn.out.0.is_empty() { 0 } else { libc::POLLOUT },
                    revents: 0,
                });
            }
            let control_ids: Vec<u64> = self.controls.keys().copied().collect();
            for id in &control_ids {
                let conn = &self.controls[id];
                fds.push(libc::pollfd {
                    fd: conn.stream.as_raw_fd(),
                    events: libc::POLLIN | if conn.out.0.is_empty() { 0 } else { libc::POLLOUT },
                    revents: 0,
                });
            }
            let devices_at = fds.len();
            for device in &self.devices {
                fds.push(pollfd(device.file.as_raw_fd()));
            }
            let power_at = fds.len();
            if let Some(stream) = &self.power.stream {
                fds.push(pollfd(stream.as_raw_fd()));
            }
            let commands_at = fds.len();
            if let Some(socket) = &self.volume_commands {
                fds.push(pollfd(socket.as_raw_fd()));
            }
            let avrcp_at = fds.len();
            if let Some(player) = &self.avrcp {
                fds.push(pollfd(player.fd()));
            }
            let inhibit_dbus_at = fds.len();
            let has_inhibit_dbus = if let Some(fd) = self.inhibit.dbus_fd() {
                fds.push(pollfd(fd));
                true
            } else {
                false
            };
            let inhibit_power_at = fds.len();
            let has_inhibit_power = if let Some(fd) = self.inhibit.power_fd() {
                fds.push(pollfd(fd));
                true
            } else {
                false
            };
            let shot_at = fds.len();
            if let Some(worker) = &self.screenshot_worker {
                fds.push(pollfd(worker.notify_fd.as_raw_fd()));
            }
            if self.pre_capture.as_ref().is_some_and(|(at, _)| at.elapsed() > PRE_CAPTURE_TTL) {
                self.pre_capture = None;
            }
            let timeout = self.timeout();
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout.as_millis().min(1000) as i32) };
            if n < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
                if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
                    break;
                }
                continue;
            }
            let ready = |i: usize| fds.get(i).is_some_and(|f| f.revents != 0);
            if ready(0) {
                self.accept_apps();
            }
            if ready(1) {
                self.accept_controls();
            }
            for (i, id) in app_ids.iter().enumerate() {
                if ready(2 + i) {
                    self.read_app(*id);
                }
            }
            for (i, id) in control_ids.iter().enumerate() {
                if ready(2 + app_ids.len() + i) {
                    self.read_control(*id);
                }
            }
            let device_ready: Vec<bool> = (0..self.devices.len()).map(|i| ready(devices_at + i)).collect();
            let events = self.read_devices(&device_ready);
            self.handle_events(events);
            if self.volume_commands.is_some() && ready(commands_at) {
                let cmds = self
                    .volume_commands
                    .as_ref()
                    .map(volume_keys::recv_sys_cmds)
                    .unwrap_or_default();
                let mut vol_actions = Vec::new();
                for cmd in cmds {
                    match cmd {
                        SysCmd::Volume(a) => vol_actions.push(a),
                        SysCmd::PreCapture => {
                            if !vol_actions.is_empty() {
                                self.change_volume(&vol_actions);
                                vol_actions.clear();
                            }
                            if !self.screen_off {
                                self.pre_capture_frame();
                            }
                        }
                        SysCmd::Screenshot => {
                            if !vol_actions.is_empty() {
                                self.change_volume(&vol_actions);
                                vol_actions.clear();
                            }
                            if !self.screen_off {
                                self.trigger_screenshot(None);
                            }
                        }
                    }
                }
                if !vol_actions.is_empty() {
                    self.change_volume(&vol_actions);
                }
            }
            if self.avrcp.is_some() && ready(avrcp_at) {
                self.read_avrcp();
            }
            if has_inhibit_dbus && ready(inhibit_dbus_at) {
                self.inhibit.read_dbus();
            }
            if has_inhibit_power && ready(inhibit_power_at) {
                self.inhibit.read_power();
            }
            if self.screenshot_worker.is_some() && ready(shot_at) {
                self.drain_screenshot_results();
            }
            if ready(power_at) && self.power.stream.is_some() {
                let events = self.power.read();
                if events.battery_low {
                    println!("system ui: battery low, pausing playback");
                    self.pause_playing();
                }
                match events.screen_on {
                    Some(false) => {
                        self.screen_off = true;
                        self.pre_capture = None;
                        self.fn_debounce.reset();
                        self.close_menu_for_screen_off();
                        if let Some(rgb) = self.rgb_leds.as_ref() {
                            rgb.on_screen_off();
                        }
                    }
                    Some(true) => {
                        self.screen_off = false;
                        self.fn_debounce.reset();
                        // Wait past gizlet-power's 1000 ms post-wake settle window
                        // before probing EVIOCGKEY for FN so a wake-time EVIOCGRAB
                        // never looks like an app swallowing FN and terminates it.
                        self.probe_at = Instant::now() + Duration::from_millis(1200);
                        let headphones = self.jack.headphones_inserted();
                        self.reconcile_onboard_jack(false, headphones);
                        if let Some(rgb) = self.rgb_leds.as_ref() {
                            rgb.on_screen_on(self.rgb_config);
                        }
                    }
                    None if self.power.stream.is_none() && self.screen_off => {
                        // Fail open if gizlet-power restarted while screen was off.
                        self.screen_off = false;
                        self.fn_debounce.reset();
                        self.probe_at = Instant::now() + Duration::from_millis(1200);
                    }
                    None => {}
                }
            }
            self.probe_home();
            self.tick();
            self.publish();
        }
        if self.launch.is_some() {
            self.dismiss_launch();
        }
        if self.menu.is_some() {
            self.close_menu();
        }
        if let Some(mut rgb) = self.rgb_leds.take() {
            rgb.shutdown();
        }
        self.bg_writer.flush();
        Ok(())
    }

    fn timeout(&self) -> Duration {
        let mut wait = TICK.saturating_sub(self.last_tick.elapsed());
        if let Some(at) = self.repeat_at {
            wait = wait.min(at.saturating_duration_since(Instant::now()));
        }
        if let Some(Handoff::ToBackground { deadline, .. } | Handoff::ToForeground { deadline, .. }) = &self.handoff {
            wait = wait.min(deadline.saturating_duration_since(Instant::now()));
        }
        if self.ungrab || !self.making_room.is_empty() {
            wait = wait.min(Duration::from_millis(30));
        }
        if self.probing() {
            wait = wait.min(self.probe_at.saturating_duration_since(Instant::now()));
        }
        if self.desktop_warning.is_some()
            || self.controls.values().any(|c| c.desktop && c.supervises.is_some())
        {
            wait = wait.min(self.desktop_check.saturating_duration_since(Instant::now()));
        }
        if let Some(open) = &self.menu {
            wait = wait.min(MENU_IDLE.saturating_sub(open.used_at.elapsed()));
            wait = wait.min(Duration::from_millis(100)); // Drain the download reader while FN is open.
        }
        if self.shutdown.is_some() {
            wait = wait.min(Duration::from_millis(100));
        }
        if let Some(launch) = &self.launch {
            wait = wait.min(launch.next_frame_at.saturating_duration_since(Instant::now()));
            wait = wait.min(launch::FRAME_INTERVAL);
        }
        wait
    }

    /// Whether FN is looked for in the controllers' key state: an app is in
    /// front that the service took FN from, and the menu is closed.
    fn probing(&self) -> bool {
        !self.screen_off
            && self.menu.is_none()
            && self.launch.is_none()
            && self.controls.values().any(|c| c.supervises.is_some())
            && self.menu_capable()
    }

    /// An app that takes a controller for itself (`EVIOCGRAB`) keeps FN's
    /// presses from the service, which then sees FN only in the controller's
    /// key state. As the menu could not have the controls either, FN ends
    /// such an app, as it did before the system menu.
    fn probe_home(&mut self) {
        let now = Instant::now();
        if now < self.probe_at || !self.probing() {
            return;
        }
        self.probe_at = now + PROBE_EVERY;
        let mut events = Events::default();
        let mut missed = false;
        for device in &mut self.devices {
            let Some(held) = device.home_held() else { continue };
            if !held {
                device.clear_home_down();
                device.probe_down = false;
                continue;
            }
            if device.probe_down || device.home_down() {
                device.probe_down = true;
                continue;
            }
            device.probe_down = true;
            // A press after the last read shows in the key state first.
            device.read(&mut events);
            missed |= !device.home_down();
        }
        let pressed = events.fn_pressed;
        self.handle_events(events);
        if missed && !pressed && self.menu.is_none() {
            if let Some((conn, id, _)) = self.supervisors().pop() {
                println!("system ui: FN while {id} holds the controller to itself, ending it");
                self.send_control(conn, "exit");
            }
        }
    }

    fn conn_id(&mut self) -> u64 {
        self.next_conn += 1;
        self.next_conn
    }

    // ---------------------------------------------------------------- app.sock

    fn accept_apps(&mut self) {
        while let Ok((stream, _)) = self.app_listener.accept() {
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let conn = self.conn_id();
            let Some((pid, uid)) = peer_cred(&stream) else { continue };
            let pid = Some(pid);
            let unit = pid.and_then(|pid| unit_of(pid).or_else(|| self.supervised(pid)));
            let mut app = AppConn {
                stream,
                lines: Lines::default(),
                out: Out::default(),
                id: unit.as_ref().map(|(id, _)| id.clone()),
                source: unit.as_ref().map_or(Source::App, |(_, source)| *source),
                pid,
                uid,
                other_audio: None,
            };
            if let (Some((id, source)), Some(pid)) = (&unit, pid) {
                self.sessions.connect(conn, id, *source, pid);
                let volume = f32::from(self.volumes.get(id)) / 100.0;
                app.out.send(&mut app.stream, &format!("volume {volume:.2}"));
                if self.menu.is_some() && *source == Source::App && self.foreground_ids().contains(id) {
                    app.out.send(&mut app.stream, "focus off");
                }
            }
            self.apps.insert(conn, app);
            self.dirty = true;
        }
    }

    /// Knows connections from app ID's process group that came before its
    /// supervisor said it runs (an app without a scope that connected at once).
    fn identify_late(&mut self, id: &str, group: u32) {
        let late: Vec<(Conn, u32)> = self
            .apps
            .iter()
            .filter(|(_, a)| a.id.is_none())
            .filter_map(|(c, a)| a.pid.filter(|pid| unsafe { libc::getpgid(*pid as libc::pid_t) } == group as i32).map(|pid| (*c, pid)))
            .collect();
        for (conn, pid) in late {
            self.sessions.connect(conn, id, Source::App, pid);
            let volume = f32::from(self.volumes.get(id)) / 100.0;
            if let Some(app) = self.apps.get_mut(&conn) {
                app.id = Some(id.to_string());
                app.source = Source::App;
            }
            self.send_app(conn, &format!("volume {volume:.2}"));
        }
    }

    /// The app a supervisor runs, when PID is in its process group (no scope).
    fn supervised(&self, pid: u32) -> Option<(String, Source)> {
        let group = unsafe { libc::getpgid(pid as libc::pid_t) };
        if group <= 0 {
            return None;
        }
        let from_supervisor = self.controls.values().filter_map(|c| c.supervises.as_ref()).find(|(_, p, _)| *p as i32 == group);
        let from_background = self.background.as_ref().filter(|b| b.pid as i32 == group).map(|b| (b.id.clone(), b.pid, 0));
        from_supervisor.cloned().or(from_background).map(|(id, _, _)| (id, Source::App))
    }

    fn read_app(&mut self, conn: Conn) {
        let Some(app) = self.apps.get_mut(&conn) else { return };
        // What it said before it hung up or stopped reading is heard before it is let go.
        let (lines, open) = read_lines(&mut app.stream, &mut app.lines);
        let gone = !(open && app.out.flush(&mut app.stream));
        for line in lines {
            self.app_line(conn, &line);
        }
        if gone && self.apps.contains_key(&conn) {
            self.drop_app(conn);
        }
    }

    fn drop_app(&mut self, conn: Conn) {
        self.apps.remove(&conn);
        if self.sessions.disconnect(conn).is_some() {
            self.dirty = true;
        }
        let failed = match &self.handoff {
            Some(Handoff::ToBackground { app, .. } | Handoff::ToForeground { app, .. }) => *app == conn,
            None => false,
        };
        if failed {
            self.handoff_failed();
        }
    }

    fn send_app(&mut self, conn: Conn, line: &str) {
        let Some(app) = self.apps.get_mut(&conn) else { return };
        if !app.out.send(&mut app.stream, line) {
            self.drop_app(conn);
        }
    }

    fn app_line(&mut self, conn: Conn, line: &str) {
        let Some(mut line) = AppLine::parse(line) else { return };
        // The Launcher also receives the path in session updates. Clear invalid
        // covers before publishing them. The FN menu validates again at decode.
        if let AppLine::Art(path) = &mut line {
            let Some(app) = self.apps.get(&conn) else { return };
            if !path.is_empty() && super::draw::open_art_file(Path::new(path.as_str()), Some(app.uid)).is_none() {
                path.clear();
            }
        }
        match line {
            AppLine::BackgroundOk => {
                if matches!(&self.handoff, Some(Handoff::ToBackground { app, .. }) if *app == conn) {
                    self.went_to_background();
                }
            }
            AppLine::ForegroundOk => {
                if matches!(&self.handoff, Some(Handoff::ToForeground { app, .. }) if *app == conn) {
                    self.came_forward();
                }
            }
            line => {
                if self.sessions.get(conn).is_none() {
                    return;
                }
                for Effect::Send(to, text) in self.sessions.apply(conn, line, Instant::now()) {
                    self.send_app(to, &text);
                }
                self.dirty = true;
            }
        }
    }

    // ---------------------------------------------------------- system-ui.sock

    fn accept_controls(&mut self) {
        while let Ok((stream, _)) = self.control_listener.accept() {
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let conn = self.conn_id();
            self.controls.insert(
                conn,
                ControlConn {
                    stream,
                    lines: Lines::default(),
                    out: Out::default(),
                    watch: false,
                    supervises: None,
                    launcher: false,
                    desktop: false,
                },
            );
        }
    }

    fn read_control(&mut self, conn: u64) {
        let Some(control) = self.controls.get_mut(&conn) else { return };
        // What it said before it hung up is handled before it is hung up on: `gizlet host media`
        // says one command and the end of what it sends, and takes the hang-up to mean it was done.
        let (lines, open) = read_lines(&mut control.stream, &mut control.lines);
        let gone = !(open && control.out.flush(&mut control.stream));
        for raw in lines {
            let Some(line) = ControlLine::parse(&raw) else {
                let verb = unknown_control_verb(&raw);
                eprintln!("system ui: ignoring unknown control line (verb={verb:?})");
                continue;
            };
            // Bringing an app forward is for the supervisor that waits, connected, to give it the
            // screen: with that one gone, the app stays in the background.
            if gone && matches!(line, ControlLine::Resume(_)) {
                continue;
            }
            self.control_line(conn, line);
        }
        if gone && self.controls.contains_key(&conn) {
            self.drop_control(conn);
        }
    }

    fn drop_control(&mut self, conn: u64) {
        self.end_desktop_ui(conn);
        let removed = self.controls.remove(&conn);
        if let Some(control) = removed {
            if control.watch && self.launch.is_some() {
                let fb = self.poll_drm_fb();
                if let Some(launch) = self.launch.as_mut() {
                    launch.detector.on_launcher_exited(fb);
                }
            }
            if let Some((id, pid, _)) = control.supervises {
                if self.launch.as_ref().is_some_and(|l| l.detector.matches_app(&id, Some(pid))) {
                    self.dismiss_launch();
                }
                self.restore_rgb_leds_after_app();
            }
        }
        if matches!(&self.handoff, Some(Handoff::ToForeground { control, .. }) if *control == conn) {
            // The supervisor gave up waiting: the app stays in the background.
            self.handoff = None;
        }
        self.dirty = true;
    }

    fn restore_rgb_leds_after_app(&self) {
        if !self.screen_off {
            if let Some(rgb) = self.rgb_leds.as_ref() {
                rgb.apply(self.rgb_config);
            }
        }
    }

    fn send_control(&mut self, conn: u64, line: &str) {
        let Some(control) = self.controls.get_mut(&conn) else { return };
        if !control.out.send(&mut control.stream, line) {
            self.drop_control(conn);
        }
    }

    fn control_register(&mut self, conn: u64, id: String, pid: u32, launcher: bool, desktop: bool) {
        self.next_conn += 1;
        let order = self.next_conn;
        if let Some(control) = self.controls.get_mut(&conn) {
            control.supervises = Some((id.clone(), pid, order));
            control.launcher = launcher;
            control.desktop = desktop;
        }
        // An app started afresh while an older copy waits in the background.
        if self.background.as_ref().is_some_and(|b| b.id == id && b.pid != pid) {
            let old = self.background.take().unwrap();
            self.stop_app(&old.id, old.pid);
        }
        self.ensure_osd();
        let owns = self.menu_capable();
        self.send_control(conn, if owns { "fn 1" } else { "fn 0" });
        self.identify_late(&id, pid);
        if self.launch.is_some() {
            let fb = self.poll_drm_fb();
            if let Some(launch) = self.launch.as_mut() {
                launch.detector.on_app_spawned(&id, pid, fb, Instant::now());
            }
        }
        self.dirty = true;
    }

    fn control_line(&mut self, conn: u64, line: ControlLine) {
        match line {
            ControlLine::Run { id, pid } => self.control_register(conn, id, pid, false, false),
            ControlLine::Launcher { id, pid } => self.control_register(conn, id, pid, true, false),
            ControlLine::Desktop { id, pid, launcher } => {
                self.control_register(conn, id, pid, launcher, true);
            }
            ControlLine::Done => {
                self.end_desktop_ui(conn);
                let ended = self.controls.get_mut(&conn).and_then(|control| {
                    control.launcher = false;
                    control.desktop = false;
                    control.supervises.take()
                });
                if let Some((id, pid, _)) = ended {
                    if self.launch.as_ref().is_some_and(|l| l.detector.matches_app(&id, Some(pid))) {
                        self.dismiss_launch();
                    }
                    self.restore_rgb_leds_after_app();
                }
                self.dirty = true;
            }
            ControlLine::Resume(id) => self.resume(conn, &id),
            ControlLine::StopBackground => self.stop_background(conn, None, "for another profile"),
            // A heavy app in the background itself comes forward instead.
            ControlLine::MakeRoom(heavy) => self.stop_background(conn, Some(&heavy), "for a heavy app"),
            ControlLine::Home => {
                let ok = self.can_go_home();
                self.to_background();
                self.send_control(conn, if ok { "ok" } else { "no" });
            }
            ControlLine::Watch => {
                if let Some(control) = self.controls.get_mut(&conn) {
                    control.watch = true;
                }
                if self.launch.as_ref().is_some_and(|l| l.detector.waiting_for_spawn()) {
                    self.dismiss_launch();
                }
                let line = self.sessions_line();
                self.send_control(conn, &line);
            }
            ControlLine::Kids(kids) => {
                if self.kids != kids {
                    self.kids = kids;
                    self.dirty = true;
                }
            }
            ControlLine::Close(id) => self.close(&id),
            ControlLine::Command(id, command) => self.command(&id, command),
            ControlLine::Volume(id, volume) => self.set_music_volume(&id, volume),
            // An app's `device.set_muted`, through the host proxy: what it is now, once done.
            ControlLine::Mute(muted) => {
                let answer = match self.set_muted(muted) {
                    Some(true) => "muted 1",
                    Some(false) => "muted 0",
                    None => "no",
                };
                self.send_control(conn, answer);
            }
            ControlLine::RgbLeds(cfg) => {
                self.rgb_config = cfg;
                if let Some(rgb) = self.rgb_leds.as_ref() {
                    rgb.apply(cfg);
                }
            }
            ControlLine::AudioTuning(cfg) => {
                self.audio_tuning = cfg;
                self.pending_boot_line_out = false;
                if let Some(mixer) = self.mixer.as_mut() {
                    mixer.set_tuning(cfg);
                }
            }
            ControlLine::LaunchStart { id, origin } => self.start_launch(conn, id, origin),
            ControlLine::LaunchStop => {
                self.dismiss_launch();
                self.send_control(conn, "ok");
            }
        }
    }

    /// Ends the app in the background, unless it is KEEP, and tells CONN which went.
    fn stop_background(&mut self, conn: u64, keep: Option<&str>, why: &str) {
        let Some(background) = self.background.take_if(|b| Some(b.id.as_str()) != keep) else {
            self.send_control(conn, "ok");
            return;
        };
        println!("system ui: stopping {} in the background {why}", background.id);
        self.stop_app(&background.id, background.pid);
        self.forget_background();
        if keep.is_some() {
            // A heavy app needs the memory, so the answer waits until the app has let it go.
            self.making_room.push((conn, background.id, background.pid, Instant::now() + MAKE_ROOM_WAIT));
        } else {
            self.send_control(conn, &format!("stopped {}", background.id));
        }
    }

    /// Answers `make-room` once the app it stopped has no process left, or at its deadline.
    fn answer_making_room(&mut self, now: Instant) {
        let (done, waiting): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.making_room).into_iter().partition(|(_, _, pid, deadline)| now >= *deadline || !group_alive(*pid));
        self.making_room = waiting;
        for (conn, id, pid, _) in done {
            if group_alive(pid) {
                eprintln!("system ui: {id} is still ending; the heavy app starts anyway");
            }
            self.send_control(conn, &format!("stopped {id}"));
        }
    }

    /// The supervisors, outermost first.
    fn supervisors(&self) -> Vec<(u64, String, u32)> {
        let mut list: Vec<(u64, String, u32, u64)> = self
            .controls
            .iter()
            .filter_map(|(conn, c)| c.supervises.as_ref().map(|(id, pid, order)| (*conn, id.clone(), *pid, *order)))
            .collect();
        list.sort_by_key(|s| s.3);
        list.into_iter().map(|(conn, id, pid, _)| (conn, id, pid)).collect()
    }

    fn foreground_ids(&self) -> Vec<String> {
        self.supervisors().into_iter().map(|(_, id, _)| id).collect()
    }

    /// The supervisor on connection `conn` runs the profile's launcher.
    fn is_launcher(&self, conn: u64) -> bool {
        self.controls.get(&conn).is_some_and(|c| c.launcher && c.supervises.is_some())
    }

    /// The profile's launcher is the innermost program in front.
    fn launcher_in_front(&self) -> bool {
        self.supervisors().last().is_some_and(|(conn, _, _)| self.is_launcher(*conn))
    }

    /// The supervisor on connection `conn` runs a guarded desktop session.
    fn is_desktop(&self, conn: u64) -> bool {
        self.controls.get(&conn).is_some_and(|c| c.desktop && c.supervises.is_some())
    }

    /// A guarded desktop session is the innermost program in front.
    fn desktop_in_front(&self) -> bool {
        self.supervisors().last().is_some_and(|(conn, _, _)| self.is_desktop(*conn))
    }

    /// The apps in front over the launcher, outermost first: what a download switch may end.
    /// The profile's launcher is left out, as the built-in Launcher is.
    fn app_stack(&self) -> Vec<(u64, String, u32)> {
        self.supervisors().into_iter().filter(|(conn, _, _)| !self.is_launcher(*conn)).collect()
    }

    /// A launcher can take a request to open an app: the built-in one, watching, or the profile's.
    fn launcher_ready(&self) -> bool {
        self.controls.values().any(|c| c.watch || (c.launcher && c.supervises.is_some()))
    }

    fn app_conn(&self, id: &str) -> Option<Conn> {
        self.apps.iter().filter(|(_, a)| a.id.as_deref() == Some(id) && a.source == Source::App).map(|(c, _)| *c).max()
    }

    // ------------------------------------------------------------- background

    /// 「回主页，继续播放」 can be offered: one app in front, declaring background
    /// audio, with a session that plays, and not in kids mode.
    fn can_go_home(&self) -> bool {
        let supervisors = self.supervisors();
        let [(conn, id, _)] = supervisors.as_slice() else { return false };
        // The profile's launcher is home itself, and desktop sessions never detach.
        !self.is_launcher(*conn)
            && !self.is_desktop(*conn)
            && !self.kids
            && self.handoff.is_none()
            && declares_background_audio(id)
            && self.sessions.by_id(id).is_some_and(|s| s.playing() && s.source == Source::App)
            && self.app_conn(id).is_some()
    }

    fn to_background(&mut self) {
        if !self.can_go_home() {
            return;
        }
        let supervisors = self.supervisors();
        let (control, id, pid) = supervisors[0].clone();
        let Some(app) = self.app_conn(&id) else { return };
        if let Some(old) = self.background.take() {
            println!("system ui: {} leaves the background for {id}", old.id);
            self.send_session(&old.id, Command::Stop);
            self.stop_app(&old.id, old.pid);
        }
        println!("system ui: sending {id} to the background");
        self.handoff = Some(Handoff::ToBackground {
            id,
            pid,
            app,
            control,
            deadline: Instant::now() + Duration::from_millis(HANDOFF_TIMEOUT_MS),
        });
        self.send_app(app, "background");
    }

    fn went_to_background(&mut self) {
        let Some(Handoff::ToBackground { id, pid, control, .. }) = self.handoff.take() else { return };
        println!("system ui: {id} plays in the background");
        set_oom_score(pid, 900);
        let _ = write_file(Path::new(BACKGROUND_FILE), &format!("{id} {pid}\n"));
        self.background = Some(Background { id, pid, idle_since: None });
        self.send_control(control, "home");
        self.dirty = true;
    }

    /// `gizlet run ID` asks first: if ID is in the background, it comes forward.
    fn resume(&mut self, control: u64, id: &str) {
        let Some(background) = self.background.clone().filter(|b| b.id == id) else {
            self.send_control(control, "no");
            return;
        };
        let Some(app) = self.app_conn(id) else {
            // Not connected: it cannot be told to come forward.
            println!("system ui: {id} in the background does not answer; ending it");
            self.stop_app(id, background.pid);
            kill_group(background.pid, libc::SIGKILL);
            self.forget_background();
            self.send_control(control, "no");
            return;
        };
        println!("system ui: bringing {id} forward");
        self.handoff = Some(Handoff::ToForeground {
            id: id.to_string(),
            pid: background.pid,
            app,
            control,
            deadline: Instant::now() + Duration::from_millis(HANDOFF_TIMEOUT_MS),
        });
        self.send_app(app, "foreground");
    }

    fn came_forward(&mut self) {
        let Some(Handoff::ToForeground { id, pid, control, .. }) = self.handoff.take() else { return };
        println!("system ui: {id} is in front again");
        set_oom_score(pid, 0);
        self.forget_background();
        self.send_control(control, &format!("resumed {pid}"));
        if let Some(launch) = self.launch.as_mut() {
            if launch.detector.on_app_resumed(&id) == ReadyAction::StartReveal && launch.phase != VisualPhase::Revealing {
                launch.phase = VisualPhase::Revealing;
                launch.phase_at = Instant::now();
            }
        }
    }

    fn handoff_failed(&mut self) {
        match self.handoff.take() {
            Some(Handoff::ToBackground { id, pid, .. }) => {
                println!("system ui: {id} did not go to the background; ending it");
                self.stop_app(&id, pid);
            }
            Some(Handoff::ToForeground { id, pid, control, .. }) => {
                println!("system ui: {id} did not come forward; ending it");
                self.stop_app(&id, pid);
                kill_group(pid, libc::SIGKILL);
                self.forget_background();
                self.send_control(control, "no");
            }
            None => {}
        }
    }

    fn forget_background(&mut self) {
        self.background = None;
        let _ = fs::remove_file(BACKGROUND_FILE);
        self.dirty = true;
    }

    /// Ends app ID: its scope stops (SIGTERM, then SIGKILL 3 s later).
    fn stop_app(&mut self, id: &str, pid: u32) {
        let scope = format!("gizlet-app-{id}.scope");
        let in_scope = fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|text| text.contains(&scope));
        if in_scope {
            let mut cmd = std::process::Command::new("systemctl");
            cmd.args(["stop", "--no-block", &scope])
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            let _ = gizlet_base::process::isolate_fds(&mut cmd)
                .spawn()
                .map(|mut child| std::thread::spawn(move || child.wait()));
        } else {
            kill_group(pid, libc::SIGTERM);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                kill_group(pid, libc::SIGKILL);
            });
        }
    }

    fn close(&mut self, id: &str) {
        if let Some(background) = self.background.clone().filter(|b| b.id == id) {
            println!("system ui: closing {id} in the background");
            self.send_session(id, Command::Stop);
            self.stop_app(id, background.pid);
            self.forget_background();
        } else {
            self.send_session(id, Command::Stop);
        }
    }

    // -------------------------------------------------------------- sessions

    fn command(&mut self, id: &str, command: Command) {
        let accepted = self.sessions.by_id(id).is_some_and(|s| s.accepts(command) || matches!(command, Command::Stop));
        if accepted {
            self.send_session(id, command);
        }
    }

    fn send_session(&mut self, id: &str, command: Command) {
        if let Some(conn) = self.sessions.by_id(id).map(|s| s.conn) {
            self.send_app(conn, &command.line());
        }
    }

    fn pause_playing(&mut self) {
        let playing: Vec<Conn> = self.sessions.all().filter(|s| s.playing()).map(|s| s.conn).collect();
        for conn in playing {
            self.send_app(conn, "pause");
        }
    }

    fn set_music_volume(&mut self, id: &str, volume: u8) {
        self.volumes.set(&self.bg_writer, id, volume.min(100));
        let line = format!("volume {:.2}", f32::from(volume.min(100)) / 100.0);
        let conns: Vec<Conn> = self.apps.iter().filter(|(_, a)| a.id.as_deref() == Some(id)).map(|(c, _)| *c).collect();
        for conn in conns {
            self.send_app(conn, &line);
        }
        self.dirty = true;
    }

    /// Connects the AVRCP player when it is time, and keeps it looking for adapters.
    fn keep_avrcp(&mut self, now: Instant) {
        if let Some(player) = self.avrcp.as_mut() {
            if let Err(error) = player.tick(now) {
                self.lose_avrcp(&error);
            }
            return;
        }
        if now < self.avrcp_at {
            return;
        }
        self.avrcp_at = now + AVRCP_RETRY;
        match Player::connect() {
            Ok(player) => {
                self.avrcp = Some(player);
                self.dirty = true;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => eprintln!("system ui: AVRCP: {error}"),
        }
    }

    fn lose_avrcp(&mut self, error: &io::Error) {
        eprintln!("system ui: AVRCP: {error}");
        self.avrcp = None;
        self.avrcp_at = Instant::now() + AVRCP_RETRY;
    }

    /// The buttons Bluetooth headphones and car stereos sent.
    fn read_avrcp(&mut self) {
        let Some(player) = self.avrcp.as_mut() else { return };
        match player.read() {
            Ok(requests) => {
                for request in requests {
                    let Some(current) = self.sessions.current() else { continue };
                    let id = current.id.clone();
                    let command = match request {
                        Request::Toggle => current.toggle(),
                        Request::Command(command) => command,
                    };
                    self.command(&id, command);
                }
            }
            Err(error) => self.lose_avrcp(&error),
        }
    }

    /// What the AVRCP player shows: the current session.
    fn avrcp_track(&self) -> avrcp::Track {
        let Some(session) = self.sessions.current() else { return avrcp::Track::default() };
        avrcp::Track {
            title: session.title.clone(),
            artist: session.artist.clone(),
            album: session.album.clone(),
            duration: session.duration,
            position: session.position_now(Instant::now()).unwrap_or(0.0),
            state: session.state,
            commands: session.commands,
        }
    }

    fn media_key(&mut self, code: u16) {
        let Some(current) = self.sessions.current() else { return };
        let id = current.id.clone();
        let command = match code {
            KEY_PLAYPAUSE | KEY_PLAYCD => current.toggle(),
            KEY_PAUSECD => Command::Pause,
            KEY_NEXTSONG => Command::Next,
            KEY_PREVIOUSSONG => Command::Previous,
            KEY_STOPCD => Command::Stop,
            _ => return,
        };
        self.command(&id, command);
    }

    fn sessions_line(&self) -> String {
        let background = self.background.as_ref().map(|b| b.id.as_str());
        let kids = self.kids;
        let json = if kids {
            serde_json::json!({ "background": background, "sessions": [] })
        } else {
            self.sessions.to_json(background, |id| self.volumes.get(id), Instant::now())
        };
        format!("sessions {json}")
    }

    /// Tells everyone what changed since the last time.
    fn publish(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.power.sync(self.sessions.any_playing());
        let track = self.avrcp_track();
        if let Some(Err(error)) = self.avrcp.as_mut().map(|player| player.show(track)) {
            self.lose_avrcp(&error);
        }
        let conns: Vec<Conn> = self.apps.keys().copied().collect();
        for conn in conns {
            let other = self.sessions.other_playing(conn);
            let Some(app) = self.apps.get_mut(&conn) else { continue };
            if app.id.is_some() && app.other_audio != Some(other) {
                app.other_audio = Some(other);
                let line = if other { "other-audio on" } else { "other-audio off" };
                if !app.out.send(&mut app.stream, line) {
                    self.drop_app(conn);
                }
            }
        }
        let line = self.sessions_line();
        if line != self.published {
            self.published = line.clone();
            let watchers: Vec<u64> = self.controls.iter().filter(|(_, c)| c.watch).map(|(id, _)| *id).collect();
            for conn in watchers {
                self.send_control(conn, &line);
            }
        }
        if self.menu.is_some() {
            self.refresh_menu();
        }
    }

    // ------------------------------------------------------------------ ticks

    fn tick(&mut self) {
        let now = Instant::now();
        if now >= self.desktop_check {
            self.desktop_check = now + Duration::from_millis(200);
            self.show_desktop_warning();
        }
        let deadline = match &self.handoff {
            Some(Handoff::ToBackground { deadline, .. } | Handoff::ToForeground { deadline, .. }) => Some(*deadline),
            None => None,
        };
        if deadline.is_some_and(|d| now >= d) {
            self.handoff_failed();
        }
        if !self.making_room.is_empty() {
            self.answer_making_room(now);
        }
        if self.shutdown.is_none() && self.menu.as_ref().is_some_and(|open| open.used_at.elapsed() >= MENU_IDLE) {
            println!("system ui: the menu was left open, closing it");
            self.close_menu();
        }
        if self.shutdown.is_some() {
            self.advance_shutdown();
        }
        if self.download_switch.is_some() {
            self.advance_download_switch();
        }
        if let Some(open) = self.menu.as_mut() {
            if let Ok(download) = open.downloads.updates.try_recv() {
                let first = std::mem::take(&mut open.select_first);
                if open.ctx.download != download {
                    open.ctx.download = download;
                    if first && open.menu.busy().is_none() {
                        open.menu = Menu::open(&open.ctx);
                    } else {
                        open.menu.refresh(&open.ctx);
                    }
                    self.redraw_menu();
                }
            }
        }
        if self.launch.is_some() {
            self.step_launch(now);
        }
        if self.ungrab {
            self.try_ungrab();
        }
        if self.warm_at.is_some_and(|at| now >= at) {
            self.warm_menu();
        }
        if let Some(at) = self.repeat_at.filter(|at| now >= *at) {
            let _ = at;
            self.repeat_at = Some(now + REPEAT_EVERY);
            for (i, input) in [Input::Up, Input::Down, Input::Left, Input::Right].into_iter().enumerate() {
                if self.held[i] {
                    self.menu_input(input);
                }
            }
        }
        if now.duration_since(self.last_tick) < TICK {
            return;
        }
        self.last_tick = now;
        if self.pending_boot_brightness.is_some()
            || self.pending_boot_volume.is_some()
            || self.pending_boot_line_out
        {
            self.try_restore_device_levels();
        }
        for err in self.bg_writer.poll_errors() {
            eprintln!("system ui: persist: {err}");
        }
        self.keep_avrcp(now);
        self.inhibit.tick(now);
        self.check_background(now);
        let (output_change, unity_needed_nodes) = self.output.tick();
        let onboard_became_ready = unity_needed_nodes.is_some();
        if let Some(nodes) = unity_needed_nodes {
            if self.mixer.is_none() {
                self.mixer = AudioVolume::detect().ok();
            }
            if let Some(mixer) = self.mixer.as_mut() {
                mixer.ensure_onboard_unity();
                self.output.mark_unity_enforced(nodes);
            }
        }
        let entered_onboard = matches!(output_change, Some((_, ActiveOutput::Onboard)));
        if let Some((old, new)) = output_change {
            self.output_changed(old, new);
        }
        if onboard_became_ready && !entered_onboard {
            let headphones = self.jack.headphones_inserted();
            self.reconcile_onboard_jack(true, headphones);
        }
        self.power.reconnect();
        self.dirty |= self.power.stream.is_some() && self.power.sent.is_none();
    }

    fn check_background(&mut self, now: Instant) {
        let Some(background) = self.background.clone() else { return };
        if !Path::new(&format!("/proc/{}", background.pid)).exists() {
            println!("system ui: {} in the background has ended", background.id);
            self.forget_background();
            return;
        }
        let playing = self.sessions.by_id(&background.id).is_some_and(|s| s.playing());
        let Some(kept) = self.background.as_mut() else { return };
        if playing {
            kept.idle_since = None;
            return;
        }
        let since = *kept.idle_since.get_or_insert(now);
        if now.duration_since(since) >= idle_limit() {
            let background = self.background.take().unwrap();
            println!("system ui: {} was paused in the background too long; ending it", background.id);
            self.stop_app(&background.id, background.pid);
            self.forget_background();
        }
    }

    fn output_changed(&mut self, old: ActiveOutput, new: ActiveOutput) {
        fn bt_mac(o: &ActiveOutput) -> Option<&str> {
            match o {
                ActiveOutput::Bluetooth(mac) => Some(mac.as_str()),
                _ => None,
            }
        }
        let bt_gone = bt_mac(&old).is_some() && bt_mac(&old) != bt_mac(&new);
        let usb_gone = matches!(&old, ActiveOutput::Usb { .. })
            && matches!(&new, ActiveOutput::Onboard);
        if bt_gone {
            println!("system ui: the Bluetooth speaker went away, pausing playback");
            self.pause_playing();
        } else if usb_gone {
            println!("system ui: USB audio unplugged, pausing playback");
            self.pause_playing();
        }
        if let Some(mixer) = self.mixer.as_mut() {
            mixer.sync_target();
        }
        match &new {
            ActiveOutput::Onboard if !matches!(&old, ActiveOutput::Onboard) => {
                let headphones = self.jack.headphones_inserted();
                if let Some(saved) = AudioVolumeStore::load(&paths::prefix()).onboard_for(headphones) {
                    self.hydrate_onboard_mute(saved);
                }
                self.reconcile_onboard_jack(true, headphones);
            }
            ActiveOutput::Usb { card, usbid, node_id, route, channels } => {
                if let Some(saved) = device_levels::saved_usb_volume(&paths::prefix(), usbid) {
                    if self.mixer.is_none() {
                        self.mixer = AudioVolume::detect().ok();
                    }
                    if let Some(mixer) = self.mixer.as_mut() {
                        let _ = mixer.set_pipewire_route_or_node_level(
                            *node_id,
                            *route,
                            *channels,
                            saved.effective_level(),
                        );
                    }
                    hydrate_saved_mute(
                        &mut self.volume_state,
                        AudioTarget::usb_target(*card, usbid),
                        saved,
                    );
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ input

    fn scan_devices(&mut self, force: bool) {
        let mtime = fs::metadata("/dev/input").and_then(|m| m.modified()).ok();
        if !force {
            if let Some((at, seen)) = self.devices_scanned {
                if at.elapsed() < Duration::from_secs(2) || seen == mtime {
                    return;
                }
            }
        }
        self.devices_scanned = Some((Instant::now(), mtime));
        let before = self.devices.len();
        self.devices.retain(|d| d.path.exists());
        let mut removed = self.devices.len() != before;
        // If gizlet-inputd is active with canonical virtual gamepads, drop any previously
        // opened raw physical gamepad nodes so we never contend with inputd's EVIOCGRAB.
        if gizlet_controllers::inputd::has_active_vpad() {
            for d in &mut self.devices {
                if d.gamepad && !d.is_vpad && d.grabbed {
                    d.grab(false);
                }
            }
            let before_vpad = self.devices.len();
            self.devices.retain(|d| !(d.gamepad && !d.is_vpad));
            removed |= self.devices.len() != before_vpad;
        }
        let Ok(dir) = fs::read_dir("/dev/input") else {
            if removed {
                self.reconcile_held_after_disconnect();
            }
            return;
        };
        let mut paths: Vec<PathBuf> = dir.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event"))).collect();
        paths.sort();
        let volume_device = resolve_volume_device(self.volume_device.as_deref(), Path::new(VOLUME_KEYS_LINK));
        if let Some(target) = volume_device.as_deref() {
            for device in &mut self.devices {
                if !device.dedicated_volume && fs::canonicalize(&device.path).ok().as_deref() == Some(target) {
                    device.dedicated_volume = true;
                    device.volume = true;
                }
            }
        }
        for path in paths {
            if self.devices.iter().any(|d| d.path == path) {
                continue;
            }
            if let Some(mut device) = Device::open(&path, volume_device.as_deref()) {
                if device.grabbable() {
                    if self.menu.is_some() {
                        device.grab(true);
                    } else if self.launch.is_some() {
                        device.grab_for_launch();
                    }
                }
                self.devices.push(device);
            }
        }
        if removed {
            self.reconcile_held_after_disconnect();
        }
    }

    fn read_devices(&mut self, ready: &[bool]) -> Events {
        let mut events = Events::default();
        let mut gone = Vec::new();
        for (i, device) in self.devices.iter_mut().enumerate() {
            if !ready.get(i).copied().unwrap_or(false) {
                continue;
            }
            if !device.read(&mut events) {
                gone.push(i);
            }
        }
        if !gone.is_empty() {
            for i in gone.into_iter().rev() {
                self.devices.remove(i);
            }
            // Clear the scan cache so a device re-enumerating at the same
            // `/dev/input/eventN` path across USB/BT suspend-resume is reopened
            // immediately even if `/dev/input` mtime did not change.
            self.devices_scanned = None;
            self.reconcile_held_after_disconnect();
        }
        events
    }

    fn reconcile_held_after_disconnect(&mut self) {
        self.held = self.held_now();
        if !self.held[..4].iter().any(|&h| h) {
            self.repeat_at = None;
        }
        self.launch_held = self.held;
        if self.ungrab {
            self.try_ungrab();
        }
    }

    fn handle_events(&mut self, events: Events) {
        let fn_triggered = self.fn_debounce.apply(&events.fn_edges, Instant::now());
        if fn_triggered && self.shutdown.is_none() {
            if self.menu.is_some() {
                self.close_menu();
            } else if self.launch.is_some() {
                self.dismiss_launch();
                if !self.supervisors().is_empty() {
                    self.open_menu();
                }
            } else {
                self.open_menu();
            }
        }
        if !events.volume.is_empty() {
            if let Some(open) = self.menu.as_mut() {
                open.used_at = BootInstant::now();
            }
            self.change_volume(&events.volume);
        }
        for code in events.media {
            self.media_key(code);
        }
        if let Some(inserted) = events.jack {
            if !inserted {
                println!("system ui: headphones out, pausing playback");
                self.pause_playing();
            }
            self.reconcile_onboard_jack(false, inserted);
        }
        if events.changed {
            if self.menu.is_some() {
                self.menu_buttons();
            } else if self.launch.is_some() {
                self.launch_buttons();
            }
        }
    }

    /// Reconciles onboard mixer gain and mute state on jack transitions or when
    /// returning to onboard playback from an external route.
    fn reconcile_onboard_jack(&mut self, from_external: bool, inserted: bool) {
        let onboard_active = matches!(self.output.current(), ActiveOutput::Onboard);
        if !onboard_active && !inserted {
            return;
        }
        if self.mixer.is_none() {
            if let Ok(mut m) = AudioVolume::detect() {
                m.set_tuning(self.audio_tuning);
                self.mixer = Some(m);
            }
        }
        let Some(mixer) = self.mixer.as_mut() else {
            return;
        };
        if !onboard_active && !mixer.uses_analog_first_line_out(inserted) {
            let _ = mixer.sync_line_out(inserted);
        }
        reconcile_onboard_jack_with(
            mixer,
            &mut self.volume_state,
            &paths::prefix(),
            &self.persister,
            onboard_active,
            from_external,
            inserted,
        );
    }

    /// Turns what the grabbed devices hold into menu presses: a button down now and not at the
    /// last look, or pressed and let go in between.
    fn menu_buttons(&mut self) {
        let now = self.held_now();
        let pressed = self.inputs(true);
        self.forget_taps();
        let before = self.held;
        self.held = now;
        let inputs = [Input::Up, Input::Down, Input::Left, Input::Right, Input::A, Input::B, Input::X];
        for (i, input) in inputs.into_iter().enumerate() {
            if pressed[i] && !before[i] {
                if i < 4 && now[i] {
                    self.repeat_at = Some(Instant::now() + REPEAT_DELAY);
                }
                self.menu_input(input);
                if self.menu.is_none() {
                    return;
                }
            }
        }
        if !now[..4].iter().any(|h| *h) {
            self.repeat_at = None;
        }
    }

    /// Which of up, down, left, right, A, B and X the controllers and keyboards hold.
    fn held_now(&self) -> [bool; 7] {
        self.inputs(false)
    }

    /// [`Self::held_now`], counting with `taps` what went down since the menu last looked too.
    fn inputs(&self, taps: bool) -> [bool; 7] {
        menu_inputs(&self.devices, &self.config, taps)
    }

    fn forget_taps(&mut self) {
        for device in &mut self.devices {
            device.tapped = Pad::default();
            device.tapped_keys = 0;
        }
    }

    fn change_volume(&mut self, actions: &[KeyAction]) {
        self.apply_volume(actions, true);
    }

    /// An app's `device.set_muted`, through the host proxy: muted or not as the Mute key does it,
    /// without the capsule (the app shows it), and on disk before it is answered. What it is now;
    /// none without a volume control.
    fn set_muted(&mut self, muted: bool) -> Option<bool> {
        let applied = self.apply_volume(&[KeyAction::SetMuted(muted)], false)?;
        self.persister.flush();
        Some(applied.muted)
    }

    /// Applies `actions` to the volume of the output sound goes to now, and keeps its level and
    /// whether it is muted. The menu shows it if it is up; else, with `capsule`, the volume capsule.
    fn apply_volume(&mut self, actions: &[KeyAction], capsule: bool) -> Option<Applied> {
        if self.mixer.is_none() {
            self.mixer = AudioVolume::detect().ok();
        }
        let mixer = self.mixer.as_mut()?;
        let target = volume_keys::detect_target(&mut self.jack);
        hydrate_bluetooth_mute(&mut self.volume_state, &target, Path::new(device_levels::BLUETOOTH_MUTED));
        let applied = match self.volume_state.apply(mixer, &target, actions.iter().copied()) {
            Ok(applied) => applied,
            Err(error) => {
                eprintln!("system ui: volume: {error}");
                return None;
            }
        };
        let saved = SavedVolume::new(applied.display_step.saturating_mul(5), applied.muted);
        match &target {
            AudioTarget::Speaker => {
                self.persister.save_speaker_volume(saved);
                self.pending_boot_volume = None;
                self.pending_boot_line_out = false;
                device_levels::mark_restored(&device_levels::volume_stamp_path(&paths::prefix()));
            }
            AudioTarget::Headphone => {
                self.persister.save_headphone_volume(saved);
                self.pending_boot_volume = None;
                self.pending_boot_line_out = false;
                device_levels::mark_restored(&device_levels::volume_stamp_path(&paths::prefix()));
            }
            AudioTarget::Usb(_) => {
                if let Some(usbid) = target.usb_id() {
                    self.persister.save_usb_volume(usbid, saved);
                }
            }
            // The device keeps its own level: only what its mute set aside, while the handheld runs.
            AudioTarget::Bluetooth(device) => {
                device_levels::keep_bluetooth_muted(Path::new(device_levels::BLUETOOTH_MUTED), device, saved);
            }
        }
        if let Some(feedback) = &self.feedback {
            feedback.send(applied.mixer_step);
        }
        if let Some(open) = self.menu.as_mut() {
            open.ctx.volume = Some(applied.display_step * 5);
            open.ctx.muted = applied.muted;
            self.redraw_menu();
        } else if capsule && self.launch.is_none() {
            if let Some(osd) = self.osd.as_ref() {
                osd.show(VolumeOsd { step: applied.display_step, muted: applied.muted, output: target.output_kind() });
            } else if Path::new("/dev/gizlet-osd").exists() {
                self.osd = OsdController::spawn();
            }
        }
        Some(applied)
    }

    // ------------------------------------------------------------------- menu

    fn ensure_osd(&mut self) {
        if self.osd.is_none() && Path::new("/dev/gizlet-osd").exists() {
            self.osd = OsdController::spawn();
        }
    }

    fn menu_capable(&self) -> bool {
        self.osd.as_ref().and_then(OsdController::full_screen).is_some()
    }

    fn end_desktop_ui(&mut self, conn: u64) {
        if self.is_desktop(conn) {
            // Automatic recovery from pressure can happen with the menu open.
            self.close_menu();
            if self.desktop_warning.take().is_some() {
                if let Some(osd) = &self.osd {
                    osd.menu(None);
                }
            }
        }
    }

    fn show_desktop_warning(&mut self) {
        if self.menu.is_some() || self.launch.is_some() {
            return;
        }
        let active = self.controls.values().any(|c| c.desktop && c.supervises.is_some());
        if !active && self.desktop_warning.is_none() {
            return;
        }
        let state = active.then(|| fs::read_to_string(DESKTOP_PRESSURE).ok()).flatten();
        let warning = match state.as_deref().map(str::trim) {
            Some("high") => Some("high"),
            Some("reclaimed") => Some("reclaimed"),
            Some("exiting") => Some("exiting"),
            _ => None,
        };
        if self.desktop_warning == warning {
            return;
        }
        let Some(osd) = &self.osd else { return };
        if let Some(token) = warning {
            let Some((w, h)) = osd.full_screen() else { return };
            let zh = settings::current().language.app_code().starts_with("zh");
            let message = match (token, zh) {
                ("high", true) => "内存紧张，请保存工作并关闭多余窗口",
                ("high", false) => "Low memory. Save your work and close extra windows.",
                ("reclaimed", true) => "内存不足，系统已关闭高占用程序",
                ("reclaimed", false) => "An app was closed to free memory.",
                (_, true) => "正在关闭桌面会话…",
                (_, false) => "Closing desktop session…",
            };
            let mut canvas = Canvas::new(w, h);
            self.renderer.memory_warning(&mut canvas, message);
            osd.menu(Some(Arc::new(canvas)));
        } else {
            osd.menu(None);
        }
        self.desktop_warning = warning;
    }

    fn suspend_inputd_and_drain(&mut self) {
        if self.inputd_suspend.is_none() {
            self.inputd_suspend = Some(gizlet_controllers::inputd::InputdSuspendLease::acquire(
                gizlet_controllers::inputd::OverrideSuspendMode::AppOnly,
            ));
        }
        // Drain synthetic sync_state transitions emitted by gizlet-inputd while
        // switching from per-app overrides back to Profile defaults so frame 0
        // of the menu or launch splash never sees a phantom tap.
        let mut dummy = Events::default();
        for device in self.devices.iter_mut().filter(|d| d.grabbed) {
            let _ = device.read(&mut dummy);
        }
    }

    fn release_inputd_suspend(&mut self) {
        self.inputd_suspend = None;
    }

    fn active_ordinary_app_id(&self) -> Option<String> {
        if self.launcher_in_front() {
            return None;
        }
        self.supervisors()
            .last()
            .map(|(_, id, _)| id.clone())
            .filter(|id| gizlet_base::names::is_valid_id(id))
    }

    fn open_menu(&mut self) {
        if self.screen_off || self.shutdown.is_some() {
            return;
        }
        if self.launch.is_some() {
            self.dismiss_launch();
        }
        if self.supervisors().is_empty() && self.controls.values().any(|c| c.watch) {
            return;
        }
        self.ensure_osd();
        if !self.menu_capable() {
            // The display mode may have changed since registration. Never kill the
            // profile's home launcher (`is_launcher`), which is stack-bottom Home.
            if let Some((conn, _, _)) = self
                .supervisors()
                .pop()
                .filter(|(conn, _, _)| self.is_desktop(*conn) && !self.is_launcher(*conn))
            {
                self.send_control(conn, "exit");
            }
            return;
        }
        self.desktop_warning = None;
        self.config = input_config();
        let frozen_frame = self
            .take_fresh_pre_capture()
            .or_else(|| gizlet_device::drm_capture::linux::capture_active_rgb().ok());
        let ctx = self.context();
        let menu = Menu::open(&ctx);
        self.download_switch = None;
        let downloads = download::Watch::start(paths::prefix(), ctx.zh);
        self.menu = Some(OpenMenu {
            menu,
            ctx,
            downloads,
            select_first: true,
            frozen_frame,
            _awake: power_lease("awake"),
            used_at: BootInstant::now(),
        });
        self.ungrab = false;
        for device in self.devices.iter_mut().filter(|d| d.grabbable()) {
            device.grab(true);
        }
        self.suspend_inputd_and_drain();
        // What is held as the menu opens is not a press in it, nor what was pressed before.
        self.held = self.held_now();
        self.forget_taps();
        self.repeat_at = None;
        self.focus("focus off");
        self.redraw_menu();
    }

    fn close_menu(&mut self) {
        if self.menu.take().is_none() {
            return;
        }
        if let Some(osd) = self.osd.as_ref() {
            osd.menu(None);
        }
        self.canvases.clear();
        self.repeat_at = None;
        self.ungrab = true;
        self.try_ungrab();
        self.focus("focus on");
    }

    /// Releases `EVIOCGRAB` immediately on all grabbed devices without waiting
    /// for keys to lift (used when handing exclusive grab off to `gizlet-power`).
    fn force_ungrab_all(&mut self) {
        self.release_inputd_suspend();
        for device in self.devices.iter_mut().filter(|d| d.grabbed) {
            device.grab(false);
        }
        self.ungrab = false;
    }

    /// Closes any active menu or launch overlay and drops grabs immediately so
    /// `gizlet-power` never hits `EBUSY` on `EVIOCGRAB` when blanking or sleeping.
    fn close_menu_for_screen_off(&mut self) {
        if self.launch.is_some() {
            self.dismiss_launch();
        }
        if self.menu.is_some() {
            self.close_menu();
        }
        self.force_ungrab_all();
    }

    /// Lets the devices go once every button is up, and tells their other
    /// readers where the sticks are now.
    fn try_ungrab(&mut self) {
        if self.devices.iter().any(|d| d.grabbed && d.any_key_down()) {
            return;
        }
        self.release_inputd_suspend();
        for device in self.devices.iter_mut().filter(|d| d.grabbed) {
            device.grab(false);
        }
        self.ungrab = false;
    }

    /// Sends LINE to the apps in front (and to programs not otherwise known,
    /// such as the Launcher).
    fn focus(&mut self, line: &str) {
        let foreground = self.foreground_ids();
        let background = self.background.as_ref().map(|b| b.id.clone());
        let conns: Vec<Conn> = self
            .apps
            .iter()
            .filter(|(_, a)| match &a.id {
                None => foreground.is_empty(),
                Some(id) => a.source == Source::App && foreground.contains(id) && background.as_ref() != Some(id),
            })
            .map(|(c, _)| *c)
            .collect();
        for conn in conns {
            self.send_app(conn, line);
        }
    }

    fn menu_input(&mut self, input: Input) {
        let Some(open) = self.menu.as_mut() else { return };
        open.used_at = BootInstant::now();
        open.select_first = false;
        let action = open.menu.input(&open.ctx, input);
        self.menu_action(action);
    }

    fn menu_action(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Redraw => {
                // The question to restart or power off warns about an update as it is now.
                if let Some(open) = self.menu.as_mut().filter(|open| open.menu.asking().is_some()) {
                    open.ctx.update = update_state(&paths::prefix());
                }
                self.redraw_menu()
            }
            Action::Close => self.close_menu(),
            Action::Screenshot => {
                let frozen = self.menu.as_mut().and_then(|open| open.frozen_frame.take());
                let app_label = self.menu.as_ref().and_then(|open| open.ctx.foreground.clone());
                self.close_menu();
                self.trigger_screenshot_with_label(frozen, app_label);
            }
            Action::Home => {
                self.close_menu();
                self.to_background();
            }
            Action::Exit => {
                self.close_menu();
                if let Some((conn, id, _)) = self.supervisors().pop() {
                    if !self.is_launcher(conn) {
                        println!("system ui: ending {id} from the menu");
                        self.send_control(conn, "exit");
                    }
                }
            }
            Action::ReturnHome => {
                self.close_menu();
                for (conn, id, _) in self.app_stack().into_iter().rev() {
                    println!("system ui: returning home from {id}");
                    self.send_control(conn, "return-home");
                }
            }
            Action::Command(command) => {
                if let Some(id) = self.menu.as_ref().and_then(|m| m.ctx.now_playing.as_ref()).map(|n| n.id.clone()) {
                    self.command(&id, command);
                }
            }
            Action::Open => {
                let id = self.menu.as_ref().and_then(|m| m.ctx.now_playing.as_ref()).map(|n| n.id.clone());
                self.close_menu();
                if let Some(id) = id {
                    if let Err(error) = apps::request_launch(&id) {
                        eprintln!("system ui: cannot open {id}: {error}");
                    }
                }
            }
            Action::CancelDownload(id) => {
                if let Some(open) = &self.menu {
                    if open.downloads.cancel.try_send(id).is_err() {
                        eprintln!("system ui: download cancellation already queued or unavailable");
                    }
                }
            }
            Action::OpenDownload(id) => {
                let Some(open) = &self.menu else { return };
                if self.handoff.is_some() || self.app_stack() != open.ctx.supervisors || !can_open_download(&id) {
                    return;
                }
                self.download_switch = Some(download::Switch::new(id, open.ctx.supervisors.clone()));
                self.close_menu();
            }
            Action::MusicVolume(volume) => {
                if let Some(id) = self.menu.as_ref().and_then(|m| m.ctx.now_playing.as_ref()).map(|n| n.id.clone()) {
                    self.set_music_volume(&id, volume);
                    if let Some(open) = self.menu.as_mut() {
                        open.ctx.music_volume = volume;
                    }
                    self.redraw_menu();
                }
            }
            Action::Volume(steps) => {
                let action = if steps > 0 { KeyAction::Up } else { KeyAction::Down };
                let actions = vec![action; steps.unsigned_abs() as usize];
                self.change_volume(&actions);
            }
            Action::Brightness(level) => {
                let clamped = level.min(100);
                let prev = self.menu.as_ref().and_then(|open| open.ctx.brightness);
                let direction = match prev {
                    Some(p) if clamped > p => 1,
                    Some(p) if clamped < p => -1,
                    _ => 0,
                };
                let mut shown = clamped;
                if let Some(backlight) = self.backlight.as_mut() {
                    match backlight.set_toward(f32::from(clamped) / 100.0, direction) {
                        Ok(actual) => {
                            let actual_pct = (actual * 100.0).round().clamp(0.0, 100.0) as u8;
                            shown = actual_pct;
                            self.persister.save_brightness_percent(actual_pct);
                            self.pending_boot_brightness = None;
                        }
                        Err(error) => eprintln!("system ui: {error}"),
                    }
                }
                if let Some(open) = self.menu.as_mut() {
                    open.ctx.brightness = Some(shown);
                }
                self.redraw_menu();
            }
            act @ (Action::ToggleAppSwapAb | Action::ToggleAppSwapXy) => {
                let is_ab = act == Action::ToggleAppSwapAb;
                if let Some(app_id) = self.active_ordinary_app_id() {
                    let snap = gizlet_controllers::inputd::query_snapshot();
                    let mut prof = snap
                        .as_ref()
                        .map(|s| s.app_input.effective(Some(&app_id)))
                        .unwrap_or_default();
                    if is_ab {
                        prof.toggle_swap_ab();
                    } else {
                        prof.toggle_swap_xy();
                    }
                    let ab = prof.is_ab_swapped();
                    let xy = prof.is_xy_swapped();
                    let _ = gizlet_controllers::inputd::send_command_oneshot(
                        &gizlet_controllers::inputd::InputdCommand::SetAppInputProfile {
                            app_id,
                            profile: prof,
                        },
                    );
                    if let Some(open) = self.menu.as_mut() {
                        open.ctx.app_swap_ab = ab;
                        open.ctx.app_swap_xy = xy;
                    }
                }
                self.redraw_menu();
            }
            Action::ToggleDpadStick => {
                let fg_app = self.active_ordinary_app_id();
                let snap = gizlet_controllers::inputd::query_snapshot();
                if let Some(open) = self.menu.as_mut() {
                    let next = !open.ctx.dpad_as_left_stick;
                    open.ctx.dpad_as_left_stick = next;
                    if let Some(app_id) = fg_app {
                        let mut prof = snap
                            .as_ref()
                            .map(|s| s.app_input.effective(Some(&app_id)))
                            .unwrap_or_default();
                        prof.dpad_as_left_stick = Some(next);
                        let _ = gizlet_controllers::inputd::send_command_oneshot(
                            &gizlet_controllers::inputd::InputdCommand::SetAppInputProfile {
                                app_id,
                                profile: prof,
                            },
                        );
                    } else {
                        let mut def = snap
                            .as_ref()
                            .map(|s| s.app_input.default.clone())
                            .unwrap_or_default();
                        def.dpad_as_left_stick = if next { Some(true) } else { None };
                        let _ = gizlet_controllers::inputd::send_command_oneshot(
                            &gizlet_controllers::inputd::InputdCommand::SetProfileDefaultInput {
                                profile: def,
                            },
                        );
                    }
                }
                self.redraw_menu();
            }
            Action::Power(menu::Power::Sleep) => {
                gizlet_base::manual_time::save_current_if_manual(Path::new(
                    gizlet_base::paths::system_data_root(),
                ));
                self.close_menu_for_screen_off();
                println!("system ui: sleeping from the menu");
                if !request_sleep() {
                    eprintln!("system ui: gizlet-power did not take the sleep request");
                }
            }
            Action::Power(power) => self.start_shutdown(power),
        }
    }

    /// Restart or power off: the menu says so, the apps in front are asked to end (the innermost
    /// first, as Quit does), and once they have, or after [`SHUTDOWN_GRACE`], systemd takes over.
    fn start_shutdown(&mut self, power: menu::Power) {
        if self.shutdown.is_some() {
            return;
        }
        let verb = if power == menu::Power::PowerOff { "powering off" } else { "restarting" };
        println!("system ui: {verb} from the menu");
        if let Some(open) = self.menu.as_mut() {
            open.menu.set_busy(power);
        }
        self.redraw_menu();
        for (conn, id, _) in self.supervisors().into_iter().rev() {
            println!("system ui: ending {id} before {verb}");
            let cmd = if self.is_launcher(conn) { "exit" } else { "return-home" };
            self.send_control(conn, cmd);
        }
        self.shutdown = Some(Shutdown { power, deadline: Instant::now() + SHUTDOWN_GRACE, done: None, accepted: false });
        self.advance_shutdown();
    }

    fn advance_shutdown(&mut self) {
        let Some(shutdown) = self.shutdown.as_ref() else { return };
        if shutdown.accepted {
            return;
        }
        let (power, deadline) = (shutdown.power, shutdown.deadline);
        if let Some(answer) = shutdown.done.as_ref().map(|done| done.try_recv()) {
            match answer {
                Err(mpsc::TryRecvError::Empty) => {}
                Ok(true) => {
                    if let Some(shutdown) = self.shutdown.as_mut() {
                        shutdown.accepted = true;
                        shutdown.done = None;
                    }
                }
                Ok(false) | Err(mpsc::TryRecvError::Disconnected) => {
                    eprintln!("system ui: systemctl did not take the request");
                    self.shutdown = None;
                    self.close_menu();
                }
            }
            return;
        }
        if !self.supervisors().is_empty() && Instant::now() < deadline {
            return;
        }
        // What the service keeps (levels, volumes) is on disk before systemd stops it.
        self.persister.flush();
        self.bg_writer.flush();
        let verb = if power == menu::Power::PowerOff { "poweroff" } else { "reboot" };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
            gizlet_base::manual_time::save_current_if_manual(std::path::Path::new(
                gizlet_base::paths::system_data_root(),
            ));
            let mut cmd = std::process::Command::new("systemctl");
            cmd.arg(verb).stdin(Stdio::null()).stdout(Stdio::null());
            let ok = gizlet_base::process::isolate_child(&mut cmd).status().is_ok_and(|s| s.success());
            let _ = tx.send(ok);
        });
        if let Some(shutdown) = self.shutdown.as_mut() {
            shutdown.done = Some(rx);
        }
    }

    fn advance_download_switch(&mut self) {
        let Some(mut switch) = self.download_switch.take() else { return };
        if self.handoff.is_some() {
            return;
        }
        let launcher = self.launcher_ready();
        match switch.step(&self.app_stack(), launcher) {
            Step::Wait => self.download_switch = Some(switch),
            Step::Exit(conn) => {
                self.send_control(conn, "return-home");
                self.download_switch = Some(switch);
            }
            Step::Launch => {
                if can_open_download(&switch.target) && !Path::new(apps::LAUNCH_REQUEST).exists() {
                    if let Err(error) = apps::request_launch(&switch.target) {
                        eprintln!("system ui: cannot open {}: {error}", switch.target);
                    }
                }
            }
            Step::Done => {}
        }
    }

    /// Gathers what the menu shows.
    fn context(&mut self) -> Context {
        let settings = settings::current();
        let lang = settings.language.app_code();
        let zh = lang.starts_with("zh");
        let foreground = self.supervisors().last().map(|(_, id, _)| display_name(id, lang));
        let launcher = self.launcher_in_front();
        let desktop = self.desktop_in_front();
        let supervisors = self.app_stack();
        let can_return_home = !supervisors.is_empty()
            && (supervisors.len() > 1
                || gizlet_session::handoff::Paths::system().read_state().has_app_return());
        let now_playing = if self.kids {
            None
        } else {
            self.sessions.current().map(|s| {
                let background = s.source == Source::Service || self.background.as_ref().is_some_and(|b| b.id == s.id);
                let art_uid = self.apps.get(&s.conn).map(|a| a.uid);
                menu::NowPlaying {
                    id: s.id.clone(),
                    app_name: display_name(&s.id, lang),
                    title: s.title.clone(),
                    subtitle: s.artist.clone(),
                    art: art_uid.map(|_| PathBuf::from(&s.art)).filter(|p| p.is_absolute()),
                    art_uid,
                    icon: package_icon(&s.id),
                    playing: s.playing(),
                    background,
                    service: s.source == Source::Service,
                    commands: s.commands,
                }
            })
        };
        let music_volume = now_playing.as_ref().map_or(100, |n| self.volumes.get(&n.id));
        if self.mixer.is_none() {
            self.mixer = AudioVolume::detect().ok();
        }
        let mut volume = self.mixer.as_mut().and_then(|m| m.get()).map(|v| (v * 100.0).round().clamp(0.0, 100.0) as u8);
        let mut muted = false;
        if volume == Some(0) {
            let target = volume_keys::detect_target(&mut self.jack);
            hydrate_bluetooth_mute(&mut self.volume_state, &target, Path::new(device_levels::BLUETOOTH_MUTED));
            if let Some(step) = self.volume_state.muted_step_for(&target) {
                volume = Some(step.saturating_mul(5));
                muted = true;
            }
        }
        let brightness = self
            .backlight
            .as_mut()
            .and_then(|b| (!b.is_blanked()).then(|| b.get()).flatten())
            .map(|v| (v * 100.0).round().clamp(0.0, 100.0) as u8)
            .or_else(|| self.menu.as_ref().and_then(|open| open.ctx.brightness));
        let inputd_snap = gizlet_controllers::inputd::query_snapshot();
        let fg_app_id = self.active_ordinary_app_id();
        let eff_profile = inputd_snap
            .as_ref()
            .map(|s| s.app_input.effective(fg_app_id.as_deref()))
            .unwrap_or_default();
        let can_app_swap = fg_app_id.is_some() && !self.kids && inputd_snap.is_some();
        let app_swap_ab = eff_profile.is_ab_swapped();
        let app_swap_xy = eff_profile.is_xy_swapped();
        let dpad_as_left_stick = eff_profile.effective_dpad_stick();
        let can_dpad_stick = inputd_snap.as_ref().is_some_and(|s| {
            s.builtin_stickless
                || dpad_as_left_stick
                || s.app_input.default.effective_dpad_stick()
        });
        let profile_swap_ab = inputd_snap
            .as_ref()
            .map_or(settings.swap_ab, |s| s.app_input.default.is_ab_swapped());
        Context {
            foreground,
            launcher,
            desktop,
            supervisors,
            download: self.menu.as_ref().and_then(|open| open.ctx.download.clone()),
            can_home: self.can_go_home(),
            can_return_home,
            now_playing,
            music_volume,
            volume,
            muted,
            brightness,
            zh,
            clock: gizlet_base::clock::now().time(settings.clock_24h),
            battery: gizlet_base::machine::battery_level(Path::new("/sys/class/power_supply")),
            kids: self.kids,
            dark: settings.theme == settings::Theme::Dark,
            swap_ab: gizlet_device::input_resolve::effective_swap_ab(&self.config, profile_swap_ab),
            can_app_swap,
            app_swap_ab,
            app_swap_xy,
            can_dpad_stick,
            dpad_as_left_stick,
            can_screenshot: true,
            power: power_actions(self.kids),
            update: update_state(&paths::prefix()),
        }
    }

    /// The sessions or the apps in front changed while the menu is up.
    fn refresh_menu(&mut self) {
        let Some(old) = self.menu.as_ref().map(|m| m.ctx.clone()) else { return };
        let mut ctx = self.context();
        // Keep what the menu itself set, which the mixer may not show yet.
        ctx.muted = old.muted;
        if let Some(open) = self.menu.as_mut() {
            if open.ctx != ctx {
                open.ctx = ctx;
                open.menu.refresh(&open.ctx);
                self.redraw_menu();
            }
        }
    }

    fn redraw_menu(&mut self) {
        let Some(open) = self.menu.as_ref() else { return };
        let Some((w, h)) = self.osd.as_ref().and_then(OsdController::full_screen) else { return };
        // The overlay holds the last frame until it gets this one; the one before is free.
        let mut canvas = if self.canvases.len() < 2 { None } else { self.canvases.pop_front() }
            .filter(|c| c.w == w && c.h == h)
            .and_then(|mut c| Arc::get_mut(&mut c).is_some().then_some(c))
            .unwrap_or_else(|| Arc::new(Canvas::new(w, h)));
        let Some(target) = Arc::get_mut(&mut canvas) else { return };
        target.clear();
        self.renderer.render(&open.menu, &open.ctx, target);
        self.canvases.push_back(Arc::clone(&canvas));
        while self.canvases.len() > 2 {
            self.canvases.pop_front();
        }
        if let Some(osd) = self.osd.as_ref() {
            osd.menu(Some(canvas));
        }
    }

    /// Draws the menu once where nobody sees it, with an app in front and
    /// something playing: the glyphs its labels need, its base and icons are
    /// ready before FN is first pressed.
    fn warm_menu(&mut self) {
        self.warm_at = None;
        self.ensure_osd();
        if self.menu.is_some() || self.launch.is_some() || !self.menu_capable() {
            return;
        }
        let Some((w, h)) = self.osd.as_ref().and_then(OsdController::full_screen) else { return };
        let started = Instant::now();
        let mut ctx = self.context();
        ctx.foreground.get_or_insert_with(|| "Gizlet".into());
        ctx.can_home = true;
        ctx.can_return_home = true;
        ctx.now_playing.get_or_insert_with(|| menu::NowPlaying {
            title: "Gizlet".into(),
            playing: true,
            background: true,
            commands: Commands::parse("play pause next previous"),
            ..menu::NowPlaying::default()
        });
        let menu = Menu::open(&ctx);
        let mut canvas = Canvas::new(w, h);
        self.renderer.render(&menu, &ctx, &mut canvas);
        if let Some(toast_layout) = OsdLayout::for_toast(w, h, w, h, 260.0, 48.0) {
            let _ = self.renderer.screenshot_toast(
                &toast_layout,
                ctx.dark,
                ctx.kids,
                if ctx.zh { "已保存截图" } else { "Screenshot saved" },
                Some("Gizlet · 640×480"),
                true,
            );
        }
        println!("system ui: menu drawn once ahead in {} ms", started.elapsed().as_millis());
    }

    // ------------------------------------------------------------- screenshots

    fn pre_capture_frame(&mut self) {
        if let Ok(frame) = gizlet_device::drm_capture::linux::capture_active_rgb() {
            self.pre_capture = Some((Instant::now(), frame));
        }
    }

    fn take_fresh_pre_capture(&mut self) -> Option<CapturedFrame> {
        let (at, frame) = self.pre_capture.take()?;
        (at.elapsed() <= PRE_CAPTURE_TTL).then_some(frame)
    }

    fn foreground_app_info(&self, lang: &str) -> (Option<String>, Option<String>) {
        let Some((conn, id, _)) = self.supervisors().pop() else {
            return (None, None);
        };
        if self.is_launcher(conn) {
            return (None, None);
        }
        let label = display_name(&id, lang);
        (Some(id), Some(label))
    }

    fn trigger_screenshot(&mut self, prefrozen: Option<CapturedFrame>) {
        let lang = settings::current().language.app_code();
        let (_, label) = self.foreground_app_info(lang);
        self.trigger_screenshot_with_label(prefrozen, label);
    }

    fn trigger_screenshot_with_label(&mut self, prefrozen: Option<CapturedFrame>, app_label: Option<String>) {
        let lang = settings::current().language.app_code();
        let zh = lang.starts_with("zh");
        let (app_id, fallback_label) = self.foreground_app_info(lang);
        let label = app_label.or(fallback_label);

        let frame = match prefrozen.or_else(|| self.take_fresh_pre_capture()) {
            Some(f) => f,
            None => match gizlet_device::drm_capture::linux::capture_active_rgb() {
                Ok(f) => f,
                Err(err) => {
                    let msg = match err {
                        CaptureError::UnsupportedFormat { .. } => {
                            if zh { "当前画面格式暂不支持截屏" } else { "Screen format not supported" }
                        }
                        _ => {
                            if zh { "截屏失败" } else { "Screenshot failed" }
                        }
                    };
                    eprintln!("system ui: screenshot capture failed: {err}");
                    self.show_screenshot_toast(msg, None, false);
                    return;
                }
            },
        };

        let profile_dir = profiles::Profiles::open().current_dir_or_mount();
        let Some(worker) = self.screenshot_worker.as_ref() else {
            eprintln!("system ui: screenshot worker unavailable");
            return;
        };
        let task = ScreenshotTask { frame, profile_dir, app_id, app_label: label };
        if let Err(err) = worker.tx.try_send(task) {
            eprintln!("system ui: screenshot queue busy ({err})");
        }
    }

    fn drain_screenshot_results(&mut self) {
        let mut results = Vec::new();
        if let Some(worker) = self.screenshot_worker.as_ref() {
            worker.drain_notify();
            while let Ok(done) = worker.rx.try_recv() {
                results.push(done);
            }
        }
        if results.is_empty() {
            return;
        }
        let zh = settings::current().language.app_code().starts_with("zh");
        for done in results {
            match done.res {
                Ok(entry) => {
                    let title = if zh { "已保存截图" } else { "Screenshot saved" };
                    let app = done.app_label.unwrap_or_else(|| {
                        if zh { "质子 OS".into() } else { "Gizlet OS".into() }
                    });
                    let sub = format!("{app} · {}×{}", entry.width, entry.height);
                    self.show_screenshot_toast(title, Some(&sub), true);
                }
                Err(err) => {
                    eprintln!("system ui: screenshot save failed: {err}");
                    let title = if err.contains("insufficient free space") {
                        if zh { "存储空间不足，无法截屏" } else { "Not enough storage space" }
                    } else if zh {
                        "截屏保存失败"
                    } else {
                        "Failed to save screenshot"
                    };
                    self.show_screenshot_toast(title, None, false);
                }
            }
        }
    }

    fn show_screenshot_toast(&mut self, title: &str, subtitle: Option<&str>, ok: bool) {
        if self.screen_off || self.menu.is_some() || self.launch.is_some() {
            return;
        }
        self.ensure_osd();
        let Some(info) = self.osd.as_ref().and_then(OsdController::screen_info) else {
            return;
        };
        let Some(layout) = OsdLayout::for_toast(info.crtc_w, info.crtc_h, info.max_w, info.max_h, 260.0, 48.0) else {
            return;
        };
        let dark = settings::current().theme == settings::Theme::Dark;
        let canvas = self.renderer.screenshot_toast(&layout, dark, self.kids, title, subtitle, ok);
        if let Some(osd) = self.osd.as_ref() {
            osd.show_toast(layout, Arc::new(canvas));
        }
    }

    // ---------------------------------------------------------- launch splash

    fn poll_drm_fb(&mut self) -> Option<u32> {
        if self.drm_probe.is_none() {
            let should_try = self.launch.as_ref().is_none_or(|l| !l.drm_probe_attempted);
            if should_try {
                if let Some(launch) = self.launch.as_mut() {
                    launch.drm_probe_attempted = true;
                }
                self.drm_probe = launch::drm::DrmProbe::open();
            }
        }
        self.drm_probe.as_mut().and_then(launch::drm::DrmProbe::active_fb_id)
    }

    fn start_launch(&mut self, conn: u64, id: String, origin: Option<(i32, i32, u32)>) {
        if self.launch.as_ref().is_some_and(|l| l.detector.app_id == id) {
            // `gizlet run` adopts the overlay before spawning the child: record the console
            // framebuffer baseline now if the Launcher has already dropped DRM.
            let fb = self.poll_drm_fb();
            if let Some(launch) = self.launch.as_mut() {
                launch.detector.on_launcher_exited(fb);
            }
            self.send_control(conn, "ok");
            return;
        }
        if self.menu.is_some() || self.desktop_warning.is_some() {
            self.send_control(conn, "no");
            return;
        }
        self.ensure_osd();
        let Some((w, h)) = self.osd.as_ref().and_then(OsdController::full_screen) else {
            self.send_control(conn, "no");
            return;
        };
        if self.launch.is_some() {
            self.dismiss_launch();
        }
        let now = Instant::now();
        let current_fb = self.poll_drm_fb();
        let has_watcher = self.controls.values().any(|c| c.watch);
        let icon_path = package_icon(&id);
        let seed = id.bytes().fold(self.next_conn as u32 ^ 0x9e37_79b9, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(u32::from(b))
        });
        let mut renderer = LaunchRenderer::new(w, h, icon_path.as_deref(), origin, seed);
        let mut frame0 = Canvas::new(w, h);
        renderer.render(&mut frame0, VisualPhase::Entering, 0.0, 0.0);
        let frame0 = Arc::new(frame0);
        let committed = self
            .osd
            .as_ref()
            .is_some_and(|osd| osd.present_sync(Arc::clone(&frame0), Duration::from_millis(120)));
        if !committed {
            self.send_control(conn, "no");
            return;
        }
        self.config = input_config();
        self.canvases.clear();
        self.canvases.push_back(frame0);
        self.ungrab = false;
        for device in self.devices.iter_mut().filter(|d| d.grabbable()) {
            device.grab_for_launch();
        }
        self.suspend_inputd_and_drain();
        // Snapshot buttons already held at launch (e.g., the A press that opened the app)
        // so the proton does not trigger an accidental jump on frame 0.
        self.launch_held = self.held_now();
        self.forget_taps();
        let detector = ReadyDetector::new(id, has_watcher, current_fb, now);
        self.launch = Some(LaunchSession {
            renderer,
            detector,
            phase: VisualPhase::Entering,
            started_at: now,
            phase_at: now,
            last_step: now,
            next_frame_at: now + launch::FRAME_INTERVAL,
            last_drm_poll: now,
            drm_probe_attempted: self.drm_probe.is_none(),
            _awake: power_lease("awake"),
        });
        self.send_control(conn, "ok");
    }

    fn dismiss_launch(&mut self) {
        if self.launch.take().is_none() {
            return;
        }
        self.canvases.clear();
        if self.menu.is_none() {
            if let Some(osd) = self.osd.as_ref() {
                osd.menu(None);
            }
            self.ungrab = true;
            self.try_ungrab();
        }
    }

    fn launch_buttons(&mut self) {
        let now = self.held_now();
        let pressed = self.inputs(true);
        self.forget_taps();
        let before = self.launch_held;
        self.launch_held = now;
        // Up (`0`) or A / Enter / Space (`4`) triggers a proton jump.
        let jumped = (pressed[0] && !before[0]) || (pressed[4] && !before[4]);
        if jumped {
            if let Some(launch) = self.launch.as_mut() {
                launch.renderer.game.jump();
            }
        }
    }

    fn step_launch(&mut self, now: Instant) {
        let need_drm_poll = self.launch.as_ref().is_some_and(|l| {
            l.phase != VisualPhase::Revealing && now.saturating_duration_since(l.last_drm_poll) >= Duration::from_millis(33)
        });
        let fb = if need_drm_poll {
            let id = self.poll_drm_fb();
            if let Some(l) = self.launch.as_mut() {
                l.last_drm_poll = now;
            }
            id
        } else {
            None
        };

        enum StepAction {
            Dismiss,
            Skip,
            Render(VisualPhase, f32, f32),
        }

        let busy = self.osd.as_ref().is_some_and(OsdController::menu_busy);
        let action = 'step: {
            let Some(launch) = self.launch.as_mut() else {
                break 'step StepAction::Skip;
            };
            if need_drm_poll {
                match launch.detector.poll(fb, now) {
                    ReadyAction::KeepLoading => {}
                    ReadyAction::Abort => break 'step StepAction::Dismiss,
                    ReadyAction::StartReveal => {
                        if launch.phase != VisualPhase::Revealing {
                            launch.phase = VisualPhase::Revealing;
                            launch.phase_at = now;
                        }
                    }
                }
            }
            if launch.phase == VisualPhase::Entering && now.saturating_duration_since(launch.phase_at) >= launch::ENTER_DUR {
                launch.phase = VisualPhase::Loading;
                launch.phase_at = now;
            }
            if launch.phase == VisualPhase::Revealing && now.saturating_duration_since(launch.phase_at) >= launch::REVEAL_DUR {
                break 'step StepAction::Dismiss;
            }
            if now < launch.next_frame_at || busy {
                break 'step StepAction::Skip;
            }
            let dt = now.saturating_duration_since(launch.last_step).as_secs_f32().clamp(0.0, 0.05);
            launch.last_step = now;
            launch.next_frame_at = now + launch::FRAME_INTERVAL;
            launch.renderer.game.update(dt, launch.phase == VisualPhase::Revealing);
            let phase_t = match launch.phase {
                VisualPhase::Entering => {
                    (now.saturating_duration_since(launch.phase_at).as_secs_f32() / launch::ENTER_DUR.as_secs_f32()).clamp(0.0, 1.0)
                }
                VisualPhase::Loading => 0.0,
                VisualPhase::Revealing => {
                    (now.saturating_duration_since(launch.phase_at).as_secs_f32() / launch::REVEAL_DUR.as_secs_f32()).clamp(0.0, 1.0)
                }
                VisualPhase::Done => 1.0,
            };
            let total_sec = now.saturating_duration_since(launch.started_at).as_secs_f32();
            StepAction::Render(launch.phase, phase_t, total_sec)
        };
        let (phase, phase_t, total_sec) = match action {
            StepAction::Dismiss => {
                self.dismiss_launch();
                return;
            }
            StepAction::Skip => return,
            StepAction::Render(phase, phase_t, total_sec) => (phase, phase_t, total_sec),
        };
        let Some((w, h)) = self.osd.as_ref().and_then(OsdController::full_screen) else {
            self.dismiss_launch();
            return;
        };
        let mut canvas = if self.canvases.len() < 2 { None } else { self.canvases.pop_front() }
            .filter(|c| c.w == w && c.h == h)
            .and_then(|mut c| Arc::get_mut(&mut c).is_some().then_some(c))
            .unwrap_or_else(|| Arc::new(Canvas::new(w, h)));
        let Some(target) = Arc::get_mut(&mut canvas) else { return };
        if let Some(launch) = self.launch.as_mut() {
            launch.renderer.render(target, phase, phase_t, total_sec);
        }
        self.canvases.push_back(Arc::clone(&canvas));
        while self.canvases.len() > 2 {
            self.canvases.pop_front();
        }
        if let Some(osd) = self.osd.as_ref() {
            osd.menu(Some(canvas));
        }
    }
}

fn pollfd(fd: i32) -> libc::pollfd {
    libc::pollfd { fd, events: libc::POLLIN, revents: 0 }
}

/// Extracts and sanitizes only the leading command verb of an unrecognized
/// `system-ui.sock` line for diagnostics without logging trailing arguments.
fn unknown_control_verb(line: &str) -> String {
    let first = line.split_whitespace().next().unwrap_or("");
    gizlet_session::system_ui::proto::clip(first, 32)
}

fn hydrate_saved_mute(state: &mut VolumeState, target: AudioTarget, saved: SavedVolume) {
    if let Some(step) = saved.remembered_step() {
        state.restore_muted(target, step);
    }
}

/// A Bluetooth device muted while nothing here remembered it (before this service restarted, or by
/// the host proxy without it): its level to come back to, from `muted_file`
/// ([`device_levels::BLUETOOTH_MUTED`]).
fn hydrate_bluetooth_mute(state: &mut VolumeState, target: &AudioTarget, muted_file: &Path) {
    let AudioTarget::Bluetooth(device) = target else { return };
    if state.muted_step_for(target).is_some() {
        return;
    }
    if let Some(saved) = device_levels::bluetooth_muted(muted_file, device) {
        hydrate_saved_mute(state, target.clone(), saved);
    }
}

trait OnboardReconciler {
    fn read_onboard_for_jack(&mut self, headphones: bool) -> Option<f32>;
    fn set_onboard(&mut self, value: f32) -> Result<(), String>;
    fn reset_onboard_boost(&mut self);
}

impl OnboardReconciler for AudioVolume {
    fn read_onboard_for_jack(&mut self, headphones: bool) -> Option<f32> {
        AudioVolume::read_onboard_for_jack(self, headphones)
    }

    fn set_onboard(&mut self, value: f32) -> Result<(), String> {
        AudioVolume::set_onboard(self, value)
    }

    fn reset_onboard_boost(&mut self) {
        AudioVolume::reset_onboard_boost(self)
    }
}

/// Whether startup should run board-default `Line Out` / `Headphone`
/// calibration before restoring saved volume.
///
/// Skipped whenever boot volume restoration (or a runtime onboard volume write)
/// has already stamped this boot (`volume_stamped == true`), so restarting
/// `system-ui` mid-session preserves live analog-first `Line Out` attenuation
/// instead of resetting `Line Out` back to its ceiling while `DAC` is near unity.
fn should_run_boot_line_out(volume_stamped: bool) -> bool {
    !volume_stamped
}

/// Reconciles onboard hardware gain, HPF state, and `VolumeState` mute memory
/// whenever the headphone jack flips (`from_external == false`) or audio returns
/// to onboard from an external route (`from_external == true`), preserving
/// independent speaker and 3.5 mm headphone volumes.
fn reconcile_onboard_jack_with(
    mixer: &mut dyn OnboardReconciler,
    volume_state: &mut VolumeState,
    prefix: &Path,
    persister: &LevelPersister,
    onboard_active: bool,
    from_external: bool,
    inserted: bool,
) {
    if !onboard_active {
        if inserted {
            mixer.reset_onboard_boost();
            let store = AudioVolumeStore::load(prefix);
            if let Some(saved) = store.onboard_for(true) {
                // Pre-stage the saved headphone level (including analog-first
                // Line Out + DAC split) while external playback is active so
                // dropping Bluetooth/USB never briefly exposes stale loud gain.
                let _ = mixer.set_onboard(saved.effective_level());
            } else if store.onboard_for(false).is_some() {
                if let Some(live) = mixer.read_onboard_for_jack(true).filter(|&v| v > 0.40) {
                    let _ = mixer.set_onboard(live.min(0.40));
                }
            }
        }
        return;
    }
    persister.flush();
    let store = AudioVolumeStore::load(prefix);
    let new_target = if inserted {
        AudioTarget::Headphone
    } else {
        AudioTarget::Speaker
    };
    let old_target = if inserted {
        AudioTarget::Speaker
    } else {
        AudioTarget::Headphone
    };
    let prev_headphones = if from_external { inserted } else { !inserted };
    let live = mixer.read_onboard_for_jack(prev_headphones);

    if !from_external && store.onboard_for(prev_headphones).is_none() {
        // Snapshot the previous output side once before switching so plugging
        // and unplugging headphones on a fresh device remembers where it was.
        match live {
            Some(v) if v > 0.0 => {
                persister.save_onboard_volume_for(prev_headphones, SavedVolume::from_fraction(v, false));
            }
            Some(_) => {
                if let Some(step) = volume_state.muted_step_for(&old_target) {
                    persister.save_onboard_volume_for(
                        prev_headphones,
                        SavedVolume::new(step.saturating_mul(5), true),
                    );
                } else {
                    persister.save_onboard_volume_for(prev_headphones, SavedVolume::new(0, false));
                }
            }
            None => {}
        }
    }

    if let Some(saved) = store.onboard_for(inserted) {
        if saved.muted {
            if let Some(step) = saved.remembered_step() {
                volume_state.restore_muted(new_target, step);
            } else {
                volume_state.clear_muted();
            }
            let _ = mixer.set_onboard(0.0);
        } else {
            if volume_state.muted_step_for(&old_target).is_some()
                || volume_state.muted_step_for(&new_target).is_some()
            {
                volume_state.clear_muted();
            }
            let _ = mixer.set_onboard(saved.effective_level());
        }
        return;
    }

    // No independent volume persisted yet for the active output side.
    if let Some(level) = live.filter(|&v| v > 0.0) {
        if volume_state.muted_step_for(&old_target).is_some()
            || volume_state.muted_step_for(&new_target).is_some()
        {
            volume_state.clear_muted();
        }
        // Whenever headphones have no saved level yet (including a first-ever
        // plug-in that happened while USB or Bluetooth owned playback), cap any
        // loud inherited speaker level at 40% so 3.5 mm earphones are never
        // blasted.
        let target_level = if inserted {
            level.min(0.40)
        } else {
            level
        };
        let _ = mixer.set_onboard(target_level);
    } else if live == Some(0.0) {
        let muted_step = volume_state
            .muted_step_for(&new_target)
            .or_else(|| volume_state.muted_step_for(&old_target));
        if let Some(step) = muted_step {
            volume_state.restore_muted(new_target, step);
        }
        let _ = mixer.set_onboard(0.0);
    } else if inserted {
        mixer.reset_onboard_boost();
    }
}

impl Device {
    fn open(path: &Path, volume_device: Option<&Path>) -> Option<Device> {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .or_else(|_| fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(path))
            .ok()?;
        let fd = file.as_raw_fd();
        if gizlet_device::virtual_input::is_broker_device_fd(fd) {
            return None;
        }
        let mut types = [0u8; 4];
        if unsafe { libc::ioctl(fd, eviocgbit(0, 4), types.as_mut_ptr()) } < 0 {
            return None;
        }
        let has = |bits: &[u8], n: usize| bits.get(n / 8).is_some_and(|b| b & (1 << (n % 8)) != 0);
        let mut keys = [0u8; KEY_BYTES];
        if has(&types, EV_KEY as usize) {
            unsafe { libc::ioctl(fd, eviocgbit(EV_KEY as u64, KEY_BYTES as u64), keys.as_mut_ptr()) };
        }
        let mut abs_bits = [0u8; ABS_COUNT / 8];
        if has(&types, EV_ABS as usize) {
            unsafe { libc::ioctl(fd, eviocgbit(EV_ABS as u64, (ABS_COUNT / 8) as u64), abs_bits.as_mut_ptr()) };
        }
        let mut name = [0u8; 64];
        unsafe { libc::ioctl(fd, EVIOCGNAME, name.as_mut_ptr()) };
        let name = String::from_utf8_lossy(&name).trim_end_matches('\0').to_string();
        let is_vpad = gizlet_controllers::inputd::is_vpad_fd(fd);
        let gamepad = (0x130..=0x13e).any(|b| has(&keys, b)) || (0x220..=0x223).any(|b| has(&keys, b));
        if gamepad && !is_vpad && gizlet_controllers::inputd::has_active_vpad() {
            return None;
        }
        let keyboard = !gamepad && (has(&keys, 28) || has(&keys, 103) || has(&keys, 1));
        let switch = has(&types, EV_SW as usize);
        let canonical = fs::canonicalize(path).ok();
        let mut dev_id = [0u16; 4];
        let bus = if unsafe { libc::ioctl(fd, EVIOCGID, dev_id.as_mut_ptr()) } >= 0 { dev_id[0] } else { 0 };
        let has_vol_keys = [KEY_MUTE, KEY_VOLUMEDOWN, KEY_VOLUMEUP].iter().any(|k| has(&keys, *k as usize));
        let dedicated_volume = is_dedicated_volume_device(&name, canonical.as_deref(), volume_device);
        // Listen to USB HID inline headset / keyboard volume keys too; Bluetooth remotes
        // are handled by gizlet-bt-remote so BUS_BLUETOOTH is left out to avoid double steps.
        let volume = dedicated_volume || (bus == BUS_USB && has_vol_keys);
        let media = [KEY_NEXTSONG, KEY_PLAYPAUSE, KEY_PREVIOUSSONG, KEY_STOPCD, KEY_PLAYCD, KEY_PAUSECD].iter().any(|k| has(&keys, *k as usize));
        // As the supervisor has it: KEY_HOMEPAGE is Home on a controller, not on a keyboard.
        let homepage_is_home = gamepad && !has(&keys, KEY_A as usize);
        let home = (has(&keys, BTN_MODE as usize) || (homepage_is_home && has(&keys, KEY_HOMEPAGE as usize))).then_some(homepage_is_home);
        if !gamepad && !keyboard && !switch && !volume && !media && home.is_none() {
            return None;
        }
        let probe = (home.is_some() || ((gamepad || keyboard) && !dedicated_volume && !switch))
            .then(|| fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(path).ok())
            .flatten();
        let mut abs = Vec::new();
        for code in [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y] {
            if !has(&abs_bits, code as usize) {
                continue;
            }
            let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
            if unsafe { libc::ioctl(fd, eviocgabs(code as u64), &mut info) } >= 0 {
                abs.push((code, info.minimum, info.maximum));
            }
        }
        Some(Device {
            file,
            path: path.to_path_buf(),
            is_vpad,
            gamepad,
            keyboard,
            switch,
            volume,
            dedicated_volume,
            abs,
            pad: Pad::default(),
            keys: 0,
            tapped: Pad::default(),
            tapped_keys: 0,
            grabbed: false,
            home,
            home_mask: 0,
            probe_down: false,
            probe,
            seen: Vec::new(),
            held_at_grab: Vec::new(),
            skip_home: 0,
            skip_home_release: 0,
        })
    }

    fn home_bit(&self, code: u16) -> u8 {
        if code == BTN_MODE {
            1
        } else if self.home == Some(true) && code == KEY_HOMEPAGE {
            2
        } else {
            0
        }
    }

    fn home_down(&self) -> bool {
        self.home_mask != 0
    }

    fn clear_home_down(&mut self) {
        self.home_mask = 0;
    }

    /// Controllers and keyboards; not the volume keys, the headphone jack or other switches.
    fn grabbable(&self) -> bool {
        (self.gamepad || self.keyboard) && !self.dedicated_volume && !self.switch
    }

    fn grab(&mut self, on: bool) {
        self.grab_mode(on, true);
    }

    /// Grabs for the launch loading overlay without recording `held_at_grab`:
    /// the newly launched app never saw the button that launched it (such as A),
    /// so releasing the grab must not replay a press+release into the app.
    fn grab_for_launch(&mut self) {
        self.grab_mode(true, false);
    }

    fn grab_mode(&mut self, on: bool, replay_held_keys: bool) {
        if self.grabbed == on {
            if on && !replay_held_keys {
                self.held_at_grab.clear();
            }
            return;
        }
        if on {
            self.seen = self.abs_values();
            self.held_at_grab = grab_held_keys(self.keys_down(), replay_held_keys);
        }
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCGRAB, if on { 1 as libc::c_int } else { 0 }) };
        if rc == 0 || !on {
            self.grabbed = on;
        }
        if !on {
            self.resync();
        }
    }

    fn abs_values(&self) -> Vec<(u16, i32)> {
        let mut values = Vec::new();
        for (code, _, _) in &self.abs {
            let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
            if unsafe { libc::ioctl(self.file.as_raw_fd(), eviocgabs(*code as u64), &mut info) } >= 0 {
                values.push((*code, info.value));
            }
        }
        values
    }

    /// Tells the device's other readers what changed while it was grabbed:
    /// the sticks that moved, and the buttons held at the grab and let go
    /// since, which they saw pressed and never released. The kernel passes on
    /// only a change, so each is sent as it was at the grab, then as it is (as
    /// gizlet-power does for sticks): a button pressed again, then released.
    fn resync(&mut self) {
        let moved = resync_values(&self.seen, &self.abs_values());
        let down = self.keys_down();
        let released = resync_released_keys(&self.held_at_grab, &down);
        self.seen.clear();
        self.held_at_grab.clear();
        if moved.is_empty() && released.is_empty() {
            return;
        }
        let skip = released.iter().filter(|key| self.home_bit(**key) != 0).count() as u8;
        let mut events: Vec<libc::input_event> = moved.iter().map(|(code, before, _)| input_event(EV_ABS, *code, *before)).collect();
        events.extend(released.iter().map(|key| input_event(EV_KEY, *key, 1)));
        events.push(input_event(EV_SYN, 0, 0));
        events.extend(moved.iter().map(|(code, _, now)| input_event(EV_ABS, *code, *now)));
        events.extend(released.iter().map(|key| input_event(EV_KEY, *key, 0)));
        events.push(input_event(EV_SYN, 0, 0));
        let bytes = unsafe { std::slice::from_raw_parts(events.as_ptr().cast::<u8>(), std::mem::size_of_val(events.as_slice())) };
        if (&self.file).write(bytes).is_ok() {
            self.skip_home = self.skip_home.saturating_add(skip);
        }
    }

    /// The keys down now, from the probe so no event is lost.
    fn key_state(&self) -> Option<[u8; KEY_BYTES]> {
        let fd = self.probe.as_ref().unwrap_or(&self.file).as_raw_fd();
        let mut keys = [0u8; KEY_BYTES];
        ((unsafe { libc::ioctl(fd, EVIOCGKEY, keys.as_mut_ptr()) }) >= 0).then_some(keys)
    }

    /// The codes of the keys down now.
    fn keys_down(&self) -> Vec<u16> {
        let Some(keys) = self.key_state() else { return Vec::new() };
        (0..KEY_BYTES * 8).filter(|code| keys[code / 8] & (1 << (code % 8)) != 0).map(|code| code as u16).collect()
    }

    fn any_key_down(&self) -> bool {
        self.key_state().is_some_and(|keys| keys.iter().any(|b| *b != 0))
    }

    /// Whether Home is down in the key state; none without Home or a probe.
    fn home_held(&self) -> Option<bool> {
        let homepage_is_home = self.home?;
        self.probe.as_ref()?;
        let keys = self.key_state()?;
        let down = |code: u16| keys.get(code as usize / 8).is_some_and(|b| b & (1 << (code % 8)) != 0);
        Some(down(BTN_MODE) || (homepage_is_home && down(KEY_HOMEPAGE)))
    }

    /// Reads what the device sent; false when it is gone.
    fn read(&mut self, events: &mut Events) -> bool {
        let mut buf: [libc::input_event; 64] = unsafe { std::mem::zeroed() };
        loop {
            let size = unsafe { libc::read(self.file.as_raw_fd(), buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf)) };
            if size < 0 {
                let error = io::Error::last_os_error();
                return matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted);
            }
            if size == 0 {
                return false;
            }
            for event in &buf[..size as usize / std::mem::size_of::<libc::input_event>()] {
                self.event(event, events);
            }
        }
    }

    fn event(&mut self, event: &libc::input_event, events: &mut Events) {
        match event.type_ {
            EV_KEY => {
                let down = event.value != 0;
                let home_bit = self.home_bit(event.code);
                if home_bit != 0 && event.value != 2 {
                    if down {
                        if self.skip_home > 0 {
                            // The service's own replay on letting go.
                            self.skip_home -= 1;
                            self.skip_home_release = self.skip_home_release.saturating_add(1);
                        } else {
                            let was_down = self.home_mask != 0;
                            self.home_mask |= home_bit;
                            events.fn_pressed = true;
                            if !was_down {
                                events.fn_edges.push(FnEdge::Press);
                            }
                        }
                    } else if self.skip_home_release > 0 {
                        self.skip_home_release -= 1;
                    } else {
                        self.home_mask &= !home_bit;
                        if self.home_mask == 0 {
                            events.fn_edges.push(FnEdge::Release);
                        }
                    }
                }
                if self.volume {
                    if let Some(action) = volume_keys::key_action(event) {
                        events.volume.push(action);
                    }
                }
                if event.value == 1 && matches!(event.code, KEY_NEXTSONG | KEY_PLAYPAUSE | KEY_PREVIOUSSONG | KEY_STOPCD | KEY_PLAYCD | KEY_PAUSECD) {
                    events.media.push(event.code);
                }
                if event.value == 2 {
                    return;
                }
                if let Some(position) = position_of(event.code) {
                    self.pad.buttons[position] = down;
                    self.tapped.buttons[position] |= down;
                    events.changed = true;
                }
                if let Some(key) = keyboard_key(event.code).and_then(gizlet_device_input::key_index) {
                    if down {
                        self.keys |= 1 << key;
                        self.tapped_keys |= 1 << key;
                    } else {
                        self.keys &= !(1 << key);
                    }
                    events.changed = true;
                }
            }
            EV_ABS => {
                let Some((_, min, max)) = self.abs.iter().find(|(c, _, _)| *c == event.code).copied() else { return };
                let value = event.value;
                match event.code {
                    ABS_HAT0X => {
                        self.pad.buttons[POS_DPAD_LEFT] = value < 0;
                        self.pad.buttons[POS_DPAD_RIGHT] = value > 0;
                    }
                    ABS_HAT0Y => {
                        self.pad.buttons[POS_DPAD_UP] = value < 0;
                        self.pad.buttons[POS_DPAD_DOWN] = value > 0;
                    }
                    code => {
                        let range = (max - min) as f32;
                        if range <= 0.0 {
                            return;
                        }
                        let slot = match code {
                            ABS_X => 0,
                            ABS_Y => 1,
                            ABS_RX => 2,
                            ABS_RY => 3,
                            ABS_Z => 4,
                            _ => 5,
                        };
                        let unit = (value - min) as f32 / range;
                        self.pad.axes[slot] = if slot >= 4 { unit } else { unit * 2.0 - 1.0 };
                    }
                }
                events.changed = true;
            }
            EV_SW if event.code == SW_HEADPHONE_INSERT => events.jack = Some(event.value != 0),
            _ => {}
        }
    }
}

/// Which of up, down, left, right, A, B and X `devices` hold, read through `config`; with `taps`,
/// also what went down since the menu last looked, though let go by now.
fn menu_inputs(devices: &[Device], config: &InputConfig, taps: bool) -> [bool; 7] {
    let pads: Vec<Pad> = devices
        .iter()
        .filter(|d| d.gamepad)
        .map(|d| {
            let mut pad = d.pad;
            if taps {
                for (held, tapped) in pad.buttons.iter_mut().zip(d.tapped.buttons) {
                    *held |= tapped;
                }
            }
            pad
        })
        .collect();
    let keys = devices.iter().filter(|d| d.keyboard).fold(0u128, |k, d| k | d.keys | if taps { d.tapped_keys } else { 0 });
    let mapped = config.resolve(&Raw { keys, pads: pads.clone() });
    let merged = Pad::merged(&pads);
    let key = |name: &str| gizlet_device_input::key_index(name).is_some_and(|i| keys & (1 << i) != 0);
    use gizlet_device_input::Button;
    [
        mapped.down(Button::Up) || merged.axes[1] < -STICK_DIRECTION || key("ArrowUp"),
        mapped.down(Button::Down) || merged.axes[1] > STICK_DIRECTION || key("ArrowDown"),
        mapped.down(Button::Left) || merged.axes[0] < -STICK_DIRECTION || key("ArrowLeft"),
        mapped.down(Button::Right) || merged.axes[0] > STICK_DIRECTION || key("ArrowRight"),
        mapped.down(Button::A) || key("Enter") || key("Space"),
        mapped.down(Button::B) || key("Escape") || key("Backspace"),
        mapped.down(Button::X),
    ]
}

const POS_DPAD_UP: usize = 11;
const POS_DPAD_DOWN: usize = 12;
const POS_DPAD_LEFT: usize = 13;
const POS_DPAD_RIGHT: usize = 14;

/// A Linux gamepad button's index in device-input's positions.
fn position_of(code: u16) -> Option<usize> {
    let name = match code {
        0x130 => "south",
        0x131 => "east",
        0x133 => "north",
        0x134 => "west",
        0x136 => "left_shoulder",
        0x137 => "right_shoulder",
        0x138 => "left_trigger",
        0x139 => "right_trigger",
        0x13a => "back",
        0x13b => "start",
        0x13d => "left_stick",
        0x13e => "right_stick",
        0x220 => "dpad_up",
        0x221 => "dpad_down",
        0x222 => "dpad_left",
        0x223 => "dpad_right",
        _ => return None,
    };
    gizlet_device_input::position_index(name)
}

/// A Linux keyboard key's W3C code, for the keys a mapping can use in the menu.
fn keyboard_key(code: u16) -> Option<&'static str> {
    const LETTERS: [(u16, &str); 26] = [
        (30, "KeyA"), (48, "KeyB"), (46, "KeyC"), (32, "KeyD"), (18, "KeyE"), (33, "KeyF"), (34, "KeyG"), (35, "KeyH"),
        (23, "KeyI"), (36, "KeyJ"), (37, "KeyK"), (38, "KeyL"), (50, "KeyM"), (49, "KeyN"), (24, "KeyO"), (25, "KeyP"),
        (16, "KeyQ"), (19, "KeyR"), (31, "KeyS"), (20, "KeyT"), (22, "KeyU"), (47, "KeyV"), (17, "KeyW"), (45, "KeyX"),
        (21, "KeyY"), (44, "KeyZ"),
    ];
    Some(match code {
        103 => "ArrowUp",
        108 => "ArrowDown",
        105 => "ArrowLeft",
        106 => "ArrowRight",
        28 => "Enter",
        57 => "Space",
        1 => "Escape",
        14 => "Backspace",
        _ => return LETTERS.iter().find(|(c, _)| *c == code).map(|(_, n)| *n),
    })
}

/// The axes that moved between SEEN and NOW: (code, then, now).
fn resync_values(seen: &[(u16, i32)], now: &[(u16, i32)]) -> Vec<(u16, i32, i32)> {
    now.iter()
        .filter_map(|&(code, value)| seen.iter().find(|(c, _)| *c == code).filter(|(_, then)| *then != value).map(|&(_, then)| (code, then, value)))
        .collect()
}

/// Keys to remember across a grab: FN menu grabs remember keys held by the
/// foreground app so releases can be replayed; launch overlay grabs do not, so
/// the launch confirm button is never replayed into the newly started app.
fn grab_held_keys(down_at_grab: Vec<u16>, replay_held_keys: bool) -> Vec<u16> {
    if replay_held_keys { down_at_grab } else { Vec::new() }
}

/// Keys that were held at grab time and have since been released.
fn resync_released_keys(held_at_grab: &[u16], down_now: &[u16]) -> Vec<u16> {
    held_at_grab.iter().copied().filter(|key| !down_now.contains(key)).collect()
}

fn input_event(kind: u16, code: u16, value: i32) -> libc::input_event {
    let mut event: libc::input_event = unsafe { std::mem::zeroed() };
    event.type_ = kind;
    event.code = code;
    event.value = value;
    event
}

/// The player's mapping, with the Launcher's A/B choice.
/// When `gizlet-inputd` is active, it already applies Profile defaults on the
/// virtual gamepad while `InputdSuspendLease(AppOnly)` is held, so skip local swap.
fn input_config() -> InputConfig {
    let mut config = InputConfig::load();
    if std::env::var_os("GIZLET_SWAP_AB").is_none() && !gizlet_controllers::inputd::is_active() {
        config.swap_ab(settings::current().swap_ab);
    }
    config
}

// ------------------------------------------------------------------- helpers

/// The PID and UID at the other end of STREAM (`SO_PEERCRED`).
fn peer_cred(stream: &UnixStream) -> Option<(u32, u32)> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len)
    };
    (rc == 0 && cred.pid > 0).then_some((cred.pid as u32, cred.uid))
}

/// The app or service PID runs in, from its cgroup.
fn unit_of(pid: u32) -> Option<(String, Source)> {
    parse_cgroup(&fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?)
}

/// Finds `gizlet-app-<id>.scope`, `gizlet-desktop-<id>.scope` or
/// `gizlet-service-<id>.service` in a `/proc/<pid>/cgroup`.
pub(crate) fn parse_cgroup(text: &str) -> Option<(String, Source)> {
    for line in text.lines() {
        let Some(path) = line.splitn(3, ':').nth(2) else { continue };
        for part in path.rsplit('/') {
            let found = part
                .strip_prefix("gizlet-app-")
                .or_else(|| part.strip_prefix("gizlet-desktop-"))
                .and_then(|r| r.strip_suffix(".scope"))
                .map(|id| (id, Source::App))
                .or_else(|| part.strip_prefix("gizlet-service-").and_then(|r| r.strip_suffix(".service")).map(|id| (id, Source::Service)));
            if let Some((id, source)) = found {
                if let Some(id) = gizlet_session::system_ui::proto::valid_id(id) {
                    return Some((id.to_string(), source));
                }
            }
        }
    }
    None
}

/// The package of app or service ID: its folder and manifest.
fn package(id: &str) -> Option<(PathBuf, Value)> {
    let lib = apps::Library::new(paths::prefix());
    if let Ok(app) = lib.lookup(id) {
        if app.manifest.kind() != apps::Kind::Runtime && app.pending_gzl.is_none() {
            let text = fs::read_to_string(app.dir.join(apps::MANIFEST)).ok()?;
            return Some((app.dir, serde_json::from_str(&text).ok()?));
        }
    }
    None
}

/// Whether app ID declares `background = ["audio"]`.
fn declares_background_audio(id: &str) -> bool {
    package(id).is_some_and(|(_, manifest)| manifest_background_audio(&manifest))
}

pub(crate) fn manifest_background_audio(manifest: &Value) -> bool {
    manifest.get("kind").and_then(Value::as_str).unwrap_or("app") == "app"
        && manifest.get("background").and_then(Value::as_array).is_some_and(|list| list.iter().any(|v| v.as_str() == Some("audio")))
}

/// ID's name in LANG, as its package gives it.
fn display_name(id: &str, lang: &str) -> String {
    let Some((_, manifest)) = package(id) else { return id.to_string() };
    let names = manifest.get("names");
    let named = |key: &str| names.and_then(|n| n.get(key)).and_then(Value::as_str).map(String::from);
    named(lang)
        .or_else(|| lang.split('-').next().and_then(named))
        .or_else(|| manifest.get("name").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| id.to_string())
}

fn package_icon(id: &str) -> Option<PathBuf> {
    let (dir, manifest) = package(id)?;
    let icon = manifest.get("icon")?.as_str()?;
    let path = dir.join(icon);
    (path.starts_with(&dir) && path.is_file()).then_some(path)
}

/// Recheck before leaving a game and again before requesting the launch.
fn can_open_download(id: &str) -> bool {
    let prefix = paths::prefix();
    gizlet_base::names::is_valid_id(id)
        && gizlet_base::parental::check_launch(&prefix, id).is_ok()
        && apps::Library::new(prefix)
            .lookup(id)
            .is_ok_and(|a| a.manifest.kind() == apps::Kind::App && a.pending_gzl.is_none())
}

/// Whether the current profile is a child's.
fn kids_profile() -> bool {
    let prefix = paths::prefix();
    let Ok(id) = profiles::Profiles::open().current_id() else { return false };
    Parental::load(&Parental::path_in(&prefix)).kids(&id)
}

fn idle_limit() -> Duration {
    let seconds = std::env::var("GIZLET_BACKGROUND_IDLE_LIMIT").ok().and_then(|s| s.parse().ok()).unwrap_or(BACKGROUND_IDLE_LIMIT_SECS);
    Duration::from_secs(seconds)
}

/// The app left in the background when the service last ran, if it still runs.
fn restore_background() -> Option<Background> {
    let text = fs::read_to_string(BACKGROUND_FILE).ok()?;
    let (id, pid) = text.trim().split_once(' ')?;
    let pid: u32 = pid.parse().ok()?;
    let id = gizlet_session::system_ui::proto::valid_id(id)?.to_string();
    if !Path::new(&format!("/proc/{pid}")).exists() {
        let _ = fs::remove_file(BACKGROUND_FILE);
        return None;
    }
    Some(Background { id, pid, idle_since: None })
}

/// Sets the OOM score of every process in PID's cgroup (its app scope).
fn set_oom_score(pid: u32, score: i32) {
    let mut pids = vec![pid];
    if let Ok(text) = fs::read_to_string(format!("/proc/{pid}/cgroup")) {
        if let Some(path) = text.lines().find_map(|l| l.strip_prefix("0::")) {
            if path.contains("gizlet-app-") {
                if let Ok(procs) = fs::read_to_string(format!("/sys/fs/cgroup{path}/cgroup.procs")) {
                    pids = procs.lines().filter_map(|p| p.trim().parse().ok()).collect();
                }
            }
        }
    }
    for pid in pids {
        let _ = fs::write(format!("/proc/{pid}/oom_score_adj"), score.to_string());
    }
}

/// Whether PID, or anything in its process group, is still running.
fn group_alive(pid: u32) -> bool {
    pid > 1 && unsafe { libc::kill(-(pid as libc::pid_t), 0) == 0 || libc::kill(pid as libc::pid_t, 0) == 0 }
}

fn kill_group(pid: u32, signal: libc::c_int) {
    if pid > 1 {
        unsafe {
            if libc::kill(-(pid as libc::pid_t), signal) != 0 {
                libc::kill(pid as libc::pid_t, signal);
            }
        }
    }
}

fn write_file(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// The music volume of each app, kept in the profile's `media-volumes`.
#[derive(Default)]
struct Volumes {
    path: Option<PathBuf>,
    levels: BTreeMap<String, u8>,
}

impl Volumes {
    fn load() -> Volumes {
        let path = profiles::Profiles::open().current_dir().ok().map(|dir| dir.join("media-volumes"));
        let levels = path.as_ref().and_then(|p| fs::read_to_string(p).ok()).map(|t| parse_volumes(&t)).unwrap_or_default();
        Volumes { path, levels }
    }

    fn get(&self, id: &str) -> u8 {
        self.levels.get(id).copied().unwrap_or(100)
    }

    fn set(&mut self, writer: &BgWriter, id: &str, level: u8) {
        if self.levels.get(id) == Some(&level) {
            return;
        }
        self.levels.insert(id.to_string(), level);
        if let Some(path) = &self.path {
            let text: String = self.levels.iter().map(|(id, level)| format!("{id} {level}\n")).collect();
            writer.write_atomic(path.clone(), text.into_bytes());
        }
    }
}

pub(crate) fn parse_volumes(text: &str) -> BTreeMap<String, u8> {
    text.lines()
        .filter_map(|line| {
            let (id, level) = line.trim().split_once(' ')?;
            let id = gizlet_session::system_ui::proto::valid_id(id)?;
            Some((id.to_string(), level.trim().parse::<u8>().ok()?.min(100)))
        })
        .collect()
}

fn power_socket() -> PathBuf {
    std::env::var_os("GIZLET_POWER_SOCKET").map_or_else(|| PathBuf::from("/run/gizlet/power.sock"), PathBuf::from)
}

/// A connection to gizlet-power holding LEASE (see services/power/lease.h)
/// until it is dropped; none without gizlet-power.
fn power_lease(lease: &str) -> Option<UnixStream> {
    let mut stream = UnixStream::connect(power_socket()).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(200))).ok()?;
    stream.write_all(format!("{lease}\n").as_bytes()).ok()?;
    stream.set_nonblocking(true).ok()?;
    Some(stream)
}

/// Asks gizlet-power to sleep as the Launcher's Sleep does (`sleep`, which only root may
/// send): once every button is up, so the A that chose it does not wake the device.
fn request_sleep() -> bool {
    let Ok(mut stream) = UnixStream::connect(power_socket()) else { return false };
    stream.set_write_timeout(Some(Duration::from_millis(200))).is_ok() && stream.write_all(b"sleep\n").is_ok()
}

/// What the menu's power row offers: Sleep when the kernel can suspend to RAM and
/// gizlet-power, which does it, listens (as the Launcher's power menu decides), then
/// Restart and Power Off, which a child's profile does not get.
fn power_actions(kids: bool) -> Vec<menu::Power> {
    let mem = fs::read_to_string("/sys/power/state").is_ok_and(|s| s.split_whitespace().any(|w| w == "mem"));
    let mut actions = Vec::with_capacity(3);
    if mem && power_socket().exists() {
        actions.push(menu::Power::Sleep);
    }
    if !kids {
        actions.extend([menu::Power::Restart, menu::Power::PowerOff]);
    }
    actions
}

/// A system update in the way: being written while its `/run/gizlet-ota.lock` is
/// `flock`ed (read from `/proc/locks`, so that looking never takes the lock from it),
/// or staged in `device/ota/pending` for the next start.
fn update_state(prefix: &Path) -> menu::Update {
    use std::os::unix::fs::MetadataExt;
    let installing = fs::metadata("/run/gizlet-ota.lock").is_ok_and(|meta| {
        let inode = format!(":{} ", meta.ino());
        fs::read_to_string("/proc/locks").is_ok_and(|locks| locks.lines().any(|l| l.contains("FLOCK") && l.contains(&inode)))
    });
    if installing {
        menu::Update::Installing
    } else if gizlet_packages::ota::pending_in(prefix).is_some() {
        menu::Update::Pending
    } else {
        menu::Update::None
    }
}

#[derive(Default)]
struct PowerEvents {
    battery_low: bool,
    screen_on: Option<bool>,
}

/// gizlet-power's `playing` lease, held while any session plays, plus
/// `watch-screen` notifications for wake restoration (joystick RGB LEDs).
#[derive(Default)]
struct Power {
    stream: Option<UnixStream>,
    lines: Lines,
    sent: Option<bool>,
    retry_at: Option<Instant>,
}

impl Power {
    /// Connects at startup, subscribes with `watch-screen`, and briefly waits
    /// for gizlet-power's initial `screen-off` / `screen-on` line so a restart
    /// while the screen is off does not re-light joystick RGB LEDs.
    fn connect_and_probe_screen_off(&mut self) -> bool {
        self.retry_at = Some(Instant::now() + Duration::from_secs(2));
        let Ok(mut stream) = UnixStream::connect(power_socket()) else {
            return false;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        if stream.write_all(b"watch-screen\n").is_err() {
            return false;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
        let mut lines = Lines::default();
        let mut buf = [0u8; 256];
        let mut screen_off = false;
        if let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                return false;
            }
            for line in lines.push(&buf[..n]) {
                match line.as_str() {
                    "screen-off" => screen_off = true,
                    "screen-on" => screen_off = false,
                    _ => {}
                }
            }
        }
        let _ = stream.set_read_timeout(None);
        if stream.set_nonblocking(true).is_ok() {
            self.stream = Some(stream);
            self.lines = lines;
            self.sent = None;
        }
        screen_off
    }

    fn reconnect(&mut self) {
        if self.stream.is_some() || self.retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.retry_at = Some(Instant::now() + Duration::from_secs(2));
        if let Ok(mut stream) = UnixStream::connect(power_socket()) {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            if stream.write_all(b"watch-screen\n").is_ok() && stream.set_nonblocking(true).is_ok() {
                self.stream = Some(stream);
                self.lines = Lines::default();
                self.sent = None;
            }
        }
    }

    fn sync(&mut self, playing: bool) {
        self.reconnect();
        if self.sent == Some(playing) {
            return;
        }
        let Some(stream) = self.stream.as_mut() else { return };
        let line: &[u8] = if playing { b"playing\n" } else { b"not playing\n" };
        if stream.write_all(line).is_ok() {
            self.sent = Some(playing);
        } else {
            self.stream = None;
        }
    }

    /// Reads gizlet-power's lines: `battery-low`, `screen-off`, `screen-on`.
    fn read(&mut self) -> PowerEvents {
        let mut events = PowerEvents::default();
        let Some(stream) = self.stream.as_mut() else { return events };
        let (lines, open) = read_lines(stream, &mut self.lines);
        if !open {
            self.stream = None;
            self.sent = None;
        }
        for line in lines {
            match line.as_str() {
                "battery-low" => {
                    events.battery_low = true;
                    // gizlet-power cleared our `playing` lease on low battery;
                    // mirror that state so `sync(true)` re-acquires it once
                    // playback resumes later (without immediately re-sending
                    // before the app finishes pausing).
                    self.sent = Some(false);
                }
                "screen-off" => events.screen_on = Some(false),
                "screen-on" => events.screen_on = Some(true),
                _ => {}
            }
        }
        events
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActiveOutput {
    Onboard,
    Usb {
        card: u32,
        usbid: String,
        node_id: u32,
        route: Option<pipewire::RouteTarget>,
        channels: usize,
    },
    Bluetooth(String),
    Cast,
}

impl ActiveOutput {
    fn same_logical_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Onboard, Self::Onboard) | (Self::Cast, Self::Cast) => true,
            (Self::Bluetooth(a), Self::Bluetooth(b)) => a.eq_ignore_ascii_case(b),
            (
                Self::Usb { card: c1, usbid: u1, .. },
                Self::Usb { card: c2, usbid: u2, .. },
            ) => c1 == c2 && u1.eq_ignore_ascii_case(u2),
            _ => false,
        }
    }
}

/// Watches PipeWire's active default audio sink asynchronously off the poll
/// thread so hardware volume keys and the FN menu stay responsive while
/// Bluetooth/USB unplug events still pause playback and restore USB levels.
#[derive(Default)]
struct OutputWatch {
    last: Option<ActiveOutput>,
    unity_enforced: pipewire::OnboardNodes,
    pending: Option<mpsc::Receiver<(ActiveOutput, pipewire::OnboardNodes)>>,
}

impl OutputWatch {
    fn probe_once() -> (ActiveOutput, pipewire::OnboardNodes) {
        let Ok(graph) = pipewire::query_graph() else {
            return (ActiveOutput::Onboard, pipewire::OnboardNodes::default());
        };
        let onboard_nodes = graph.onboard_nodes();
        let active = match graph.default_sink() {
            Some(sink) => match &sink.kind {
                SinkKind::CastNull => ActiveOutput::Cast,
                SinkKind::Bluetooth { mac, .. } => ActiveOutput::Bluetooth(mac.clone()),
                SinkKind::Usb { vid_pid, card } => {
                    let usbid = vid_pid
                        .clone()
                        .or_else(|| gizlet_device::usb_audio::active_playback_card().map(|c| c.usbid))
                        .unwrap_or_default();
                    ActiveOutput::Usb {
                        card: card.unwrap_or(0),
                        usbid,
                        node_id: sink.id,
                        route: sink.route_target(),
                        channels: sink.channels,
                    }
                }
                SinkKind::Onboard | SinkKind::Other => ActiveOutput::Onboard,
            },
            None => ActiveOutput::Onboard,
        };
        (active, onboard_nodes)
    }

    fn seed(&mut self, output: ActiveOutput, onboard_nodes: pipewire::OnboardNodes) {
        self.last = Some(output);
        self.unity_enforced = onboard_nodes;
    }

    fn mark_unity_enforced(&mut self, onboard_nodes: pipewire::OnboardNodes) {
        if onboard_nodes.hw_id.is_some() {
            self.unity_enforced.hw_id = onboard_nodes.hw_id;
        }
        if onboard_nodes.boost_id.is_some() {
            self.unity_enforced.boost_id = onboard_nodes.boost_id;
        }
    }

    fn current(&self) -> ActiveOutput {
        self.last.clone().unwrap_or(ActiveOutput::Onboard)
    }

    fn apply_probe(
        &mut self,
        next: ActiveOutput,
        onboard_nodes: pipewire::OnboardNodes,
    ) -> (Option<(ActiveOutput, ActiveOutput)>, Option<pipewire::OnboardNodes>) {
        let needs_unity = onboard_nodes
            .needs_unity(self.unity_enforced)
            .then_some(onboard_nodes);
        let prev = self.last.replace(next.clone());
        let transition = prev.and_then(|old| (!old.same_logical_target(&next)).then_some((old, next)));
        (transition, needs_unity)
    }

    /// Consumes any completed background PipeWire probe and schedules the next
    /// probe; returns `(transition, nodes_needing_unity)`.
    fn tick(&mut self) -> (Option<(ActiveOutput, ActiveOutput)>, Option<pipewire::OnboardNodes>) {
        let mut transition = None;
        let mut needs_unity = None;

        if let Some(rx) = self.pending.as_ref() {
            match rx.try_recv() {
                Ok((next, onboard_nodes)) => {
                    self.pending = None;
                    let (t, u) = self.apply_probe(next, onboard_nodes);
                    transition = t;
                    needs_unity = u;
                }
                Err(mpsc::TryRecvError::Empty) => return (None, None),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                }
            }
        }

        if self.pending.is_none() && pipewire::socket_ready() {
            let (tx, rx) = mpsc::channel();
            if std::thread::Builder::new()
                .name("pw-output-watch".into())
                .spawn(move || {
                    let _ = tx.send(Self::probe_once());
                })
                .is_ok()
            {
                self.pending = Some(rx);
            }
        }

        (transition, needs_unity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad_device() -> Device {
        Device {
            file: File::open("/dev/null").unwrap(),
            path: PathBuf::from("/dev/input/event9"),
            is_vpad: false,
            gamepad: true,
            keyboard: false,
            switch: false,
            volume: false,
            dedicated_volume: false,
            abs: Vec::new(),
            pad: Pad::default(),
            keys: 0,
            tapped: Pad::default(),
            tapped_keys: 0,
            grabbed: false,
            home: None,
            home_mask: 0,
            probe_down: false,
            probe: None,
            seen: Vec::new(),
            held_at_grab: Vec::new(),
            skip_home: 0,
            skip_home_release: 0,
        }
    }

    fn key_event(code: u16, value: i32) -> libc::input_event {
        let mut event: libc::input_event = unsafe { std::mem::zeroed() };
        event.type_ = EV_KEY;
        event.code = code;
        event.value = value;
        event
    }

    /// A connection as the service holds one: the other end, and its own end, not blocking.
    fn connection() -> (UnixStream, UnixStream) {
        let (program, service) = UnixStream::pair().unwrap();
        service.set_nonblocking(true).unwrap();
        (program, service)
    }

    #[test]
    fn what_a_program_says_before_it_hangs_up_is_still_heard() {
        // As `gizlet host media` sends: a command, then the end of what it sends, before the
        // service reads anything.
        let (mut program, mut service) = connection();
        program.write_all(b"command io.gizlet.live pause\n").unwrap();
        program.shutdown(std::net::Shutdown::Write).unwrap();
        let (lines, open) = read_lines(&mut service, &mut Lines::default());
        assert_eq!((lines.as_slice(), open), (["command io.gizlet.live pause".to_string()].as_slice(), false));
        assert_eq!(ControlLine::parse(&lines[0]), Some(ControlLine::Command("io.gizlet.live".into(), Command::Pause)));
        // Hanging up once it has handled it is the answer the program waits for.
        drop(service);
        let mut rest = Vec::new();
        program.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty());
        // Gone altogether: what it finished saying is heard all the same, a line it did not finish is not.
        let (mut program, mut service) = connection();
        program.write_all(b"volume io.gizlet.live 40\ncommand io.gizl").unwrap();
        drop(program);
        let (lines, open) = read_lines(&mut service, &mut Lines::default());
        assert_eq!((lines, open), (vec!["volume io.gizlet.live 40".to_string()], false));
        // Still there: what came so far, and open.
        let (mut program, mut service) = connection();
        program.write_all(b"watch\n").unwrap();
        let (lines, open) = read_lines(&mut service, &mut Lines::default());
        assert_eq!((lines, open), (vec!["watch".to_string()], true));
        assert_eq!(read_lines(&mut service, &mut Lines::default()), (Vec::new(), true), "nothing more yet");
    }

    #[test]
    fn a_press_let_go_in_the_same_read_still_counts_once() {
        let config = InputConfig::default();
        let (down, a) = (1, 4);
        let mut devices = vec![pad_device()];
        let mut events = Events::default();
        // D-pad down, then A, each pressed and let go, all read at once behind a slow frame.
        for (code, value) in [(0x221, 1), (0x221, 0), (0x131, 1), (0x131, 0)] {
            devices[0].event(&key_event(code, value), &mut events);
        }
        assert!(events.changed);
        assert_eq!(menu_inputs(&devices, &config, false), [false; 7], "nothing is held now");
        let pressed = menu_inputs(&devices, &config, true);
        assert!(pressed[down] && pressed[a], "{pressed:?}");
        assert_eq!(pressed.iter().filter(|p| **p).count(), 2);
        // Once looked at, they are forgotten: the next read without presses has none.
        devices[0].tapped = Pad::default();
        assert_eq!(menu_inputs(&devices, &config, true), [false; 7]);
        // A button still held is a press only by being held, as before.
        devices[0].event(&key_event(0x220, 1), &mut events);
        devices[0].event(&key_event(0x220, 2), &mut events);
        assert!(menu_inputs(&devices, &config, false)[0] && menu_inputs(&devices, &config, true)[0]);
    }

    #[test]
    fn finds_the_app_or_service_in_a_cgroup() {
        let app = "0::/system.slice/gizlet-app-io.gizlet.live.scope\n";
        assert_eq!(parse_cgroup(app), Some(("io.gizlet.live".into(), Source::App)));
        for leaf in ["desktop", "work-123"] {
            let line = format!("0::/system.slice/gizlet-desktop-dev.example.desktop.scope/{leaf}\n");
            assert_eq!(parse_cgroup(&line), Some(("dev.example.desktop".into(), Source::App)));
        }
        let service = "0::/system.slice/gizlet-service-io.gizlet.dlna.service\n";
        assert_eq!(parse_cgroup(service), Some(("io.gizlet.dlna".into(), Source::Service)));
        assert_eq!(parse_cgroup("0::/system.slice/gizlet-session.service\n"), None);
        assert_eq!(parse_cgroup("0::/system.slice/gizlet-app-../etc.scope\n"), None);
    }

    #[test]
    fn reads_background_audio_from_the_manifest() {
        let audio: Value = serde_json::from_str(r#"{"kind":"app","background":["audio"]}"#).unwrap();
        assert!(manifest_background_audio(&audio));
        let schema1: Value = serde_json::from_str(r#"{"background":["audio"]}"#).unwrap();
        assert!(manifest_background_audio(&schema1));
        let none: Value = serde_json::from_str(r#"{"kind":"app"}"#).unwrap();
        assert!(!manifest_background_audio(&none));
        let service: Value = serde_json::from_str(r#"{"kind":"service","background":["audio"]}"#).unwrap();
        assert!(!manifest_background_audio(&service));
    }

    #[test]
    fn reads_the_music_volumes() {
        let levels = parse_volumes("io.gizlet.live 80\nbad line\nio.gizlet.dlna 250\n../x 3\n");
        assert_eq!(levels.get("io.gizlet.live"), Some(&80));
        assert_eq!(levels.get("io.gizlet.dlna"), Some(&100));
        assert_eq!(levels.len(), 2);
    }

    #[test]
    fn maps_linux_codes_to_device_input() {
        assert_eq!(position_of(0x131), gizlet_device_input::position_index("east"));
        assert_eq!(position_of(0x220), Some(POS_DPAD_UP));
        assert_eq!(position_of(0x223), Some(POS_DPAD_RIGHT));
        assert_eq!(keyboard_key(103), Some("ArrowUp"));
        assert_eq!(keyboard_key(45), Some("KeyX"));
        for name in ["ArrowUp", "Enter", "Escape", "KeyZ"] {
            assert!(gizlet_device_input::key_index(name).is_some(), "{name} is a device-input key");
        }
    }

    #[test]
    fn music_volumes_persist_atomically_via_bg_writer() {
        let dir = std::env::temp_dir().join(format!("gizlet-sysui-media-vol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("media-volumes");
        let writer = BgWriter::start();
        let mut volumes = Volumes { path: Some(path.clone()), levels: BTreeMap::new() };
        volumes.set(&writer, "io.gizlet.live", 65);
        volumes.set(&writer, "io.gizlet.radio", 30);
        writer.flush();
        let parsed = parse_volumes(&fs::read_to_string(&path).unwrap());
        assert_eq!(parsed.get("io.gizlet.live"), Some(&65));
        assert_eq!(parsed.get("io.gizlet.radio"), Some(&30));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hydrate_saved_mute_restores_pre_mute_step_and_skips_unmuted() {
        let mut state = VolumeState::default();
        hydrate_saved_mute(&mut state, AudioTarget::Speaker, SavedVolume::new(40, false));
        assert_eq!(state.muted_step_for(&AudioTarget::Speaker), None);

        hydrate_saved_mute(&mut state, AudioTarget::Speaker, SavedVolume::new(40, true));
        assert_eq!(state.muted_step_for(&AudioTarget::Speaker), Some(8));
    }

    struct MockOnboardMixer {
        hw_db: f32,
        boost_db: f32,
        muted: bool,
        headphones: bool,
    }

    impl MockOnboardMixer {
        fn curve(headphones: bool) -> gizlet_device::audio_volume::Curve {
            gizlet_device::audio_volume::OnboardPath {
                is_dac: false,
                has_internal_speakers: false,
                has_playback_mux: true,
                jack_inserted: headphones,
                cast_active: false,
                has_boost_control: true,
            }
            .curve(-95.0, 0.0)
            .unwrap()
        }

        fn level(&self) -> f32 {
            if self.muted {
                return 0.0;
            }
            let c = Self::curve(self.headphones);
            c.level(self.hw_db + if c.boost > 0.0 { self.boost_db.max(0.0) } else { 0.0 })
        }
    }

    impl OnboardReconciler for MockOnboardMixer {
        fn read_onboard_for_jack(&mut self, headphones: bool) -> Option<f32> {
            if self.muted {
                return Some(0.0);
            }
            let c = Self::curve(headphones);
            Some(c.level(self.hw_db + if c.boost > 0.0 { self.boost_db.max(0.0) } else { 0.0 }))
        }

        fn set_onboard(&mut self, value: f32) -> Result<(), String> {
            let v = value.clamp(0.0, 1.0);
            if v <= 0.0 {
                self.muted = true;
                self.hw_db = -95.0;
                self.boost_db = 0.0;
                return Ok(());
            }
            self.muted = false;
            let (hw_db, sv_db) = Self::curve(self.headphones).split_db(v).unwrap();
            self.hw_db = hw_db;
            self.boost_db = sv_db;
            Ok(())
        }

        fn reset_onboard_boost(&mut self) {
            self.boost_db = 0.0;
        }
    }

    #[test]
    fn settings_change_and_unmute_reconcile_across_jack_and_external_routes() {
        let dir = std::env::temp_dir().join(format!("gizlet-jack-reconcile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let writer = Arc::new(BgWriter::start());
        let persister = LevelPersister::new(dir.clone(), Arc::clone(&writer));

        // 1. Fresh device at 100% speaker -> first headphone insert caps at safe 40%
        //    without mutating speaker memory; unplug restores speaker 100%.
        let mut mixer = MockOnboardMixer { hw_db: 0.0, boost_db: 0.0, muted: false, headphones: false };
        mixer.set_onboard(1.0).unwrap();
        let mut state = VolumeState::default();
        persister.save_speaker_volume(SavedVolume::new(100, false));
        persister.flush();
        mixer.headphones = true;
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, true, false, true);
        assert!((mixer.level() - 0.40).abs() < 1e-4, "first-time HP must cap at 40%: {}", mixer.level());
        assert_eq!(mixer.boost_db, 0.0);
        // Save independent headphone volume (25%); unplugging restores speaker 100%.
        mixer.set_onboard(0.25).unwrap();
        persister.save_headphone_volume(SavedVolume::new(25, false));
        persister.flush();
        mixer.headphones = false;
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, true, false, false);
        assert!((mixer.level() - 1.0).abs() < 1e-4, "unplug must restore speaker 100%: {}", mixer.level());
        assert_eq!(mixer.boost_db, 4.0);
        // Re-inserting headphones restores independent 25% headphone volume cleanly.
        mixer.headphones = true;
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, true, false, true);
        assert!((mixer.level() - 0.25).abs() < 1e-4, "re-insert must restore HP 25%: {}", mixer.level());
        assert_eq!(mixer.boost_db, 0.0);

        // 2. Muted in sysui on speaker -> External Settings sets HP 35% unmuted -> jack insert clears stale mute.
        state.restore_muted(AudioTarget::Speaker, 16);
        mixer.headphones = false;
        mixer.set_onboard(0.35).unwrap();
        persister.save_headphone_volume(SavedVolume::new(35, false));
        mixer.headphones = true;
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, true, false, true);
        assert!((mixer.level() - 0.35).abs() < 1e-4);
        assert_eq!(state.muted_step_for(&AudioTarget::Speaker), None);
        assert_eq!(state.muted_step_for(&AudioTarget::Headphone), None);

        // 3. Muted externally on headphones via host_broker (65%, muted=true) -> jack insert keeps mute at step 13.
        mixer.set_onboard(0.0).unwrap();
        persister.save_headphone_volume(SavedVolume::new(65, true));
        mixer.headphones = true;
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, true, false, true);
        assert!(mixer.muted);
        assert_eq!(mixer.boost_db, 0.0);
        assert_eq!(state.muted_step_for(&AudioTarget::Headphone), Some(13));

        // 4. Play onboard at 100% (boost +4) -> switch to USB -> insert headphones -> return onboard.
        state.clear_muted();
        mixer.headphones = false;
        mixer.set_onboard(1.0).unwrap();
        persister.save_speaker_volume(SavedVolume::new(100, false));
        persister.save_headphone_volume(SavedVolume::new(70, false));
        assert_eq!(mixer.boost_db, 4.0);
        // Jack inserted while USB owns playback clears Gizlet Boost immediately.
        mixer.headphones = true;
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, false, false, true);
        assert_eq!(mixer.boost_db, 0.0, "headphones plugged during USB/BT must clear speaker boost");
        // Returning from USB keeps headphones boost at 0.0 dB and restores independent 70% HP level.
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, true, true, true);
        assert_eq!(mixer.boost_db, 0.0);
        assert!((mixer.level() - 0.70).abs() < 1e-4);

        // 5. Low 5% headphone level -> USB -> return onboard must restore 5% instead of 0.
        mixer.headphones = true;
        mixer.set_onboard(0.05).unwrap();
        persister.save_headphone_volume(SavedVolume::new(5, false));
        persister.flush();
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, false, false, true);
        reconcile_onboard_jack_with(&mut mixer, &mut state, &dir, &persister, true, true, true);
        assert!(
            (mixer.level() - 0.05).abs() < 1e-4,
            "5% saved headphone level must be restored instead of dropping to 0: {}",
            mixer.level()
        );

        // 6. Fresh device with 100% speaker (no headphone saved yet): user plugs in
        //    headphones while Bluetooth/USB owns playback, then returns to onboard.
        //    The return transition (`from_external = true`) must still apply the 40%
        //    initial headphone cap instead of blasting 100% speaker level.
        let dir2 = std::env::temp_dir().join(format!("gizlet-jack-reconcile-ext-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir2);
        fs::create_dir_all(&dir2).unwrap();
        let persister2 = LevelPersister::new(dir2.clone(), Arc::clone(&writer));
        persister2.save_speaker_volume(SavedVolume::new(100, false));
        persister2.flush();
        let mut state2 = VolumeState::default();
        let mut mixer2 = MockOnboardMixer { hw_db: 0.0, boost_db: 0.0, muted: false, headphones: false };
        mixer2.set_onboard(1.0).unwrap();
        // Plug in headphones while external BT/USB owns playback (inactive onboard).
        // Because speaker memory is already saved and headphones are unsaved, the
        // inactive-onboard path pre-stages the safe 40% cap right away so dropping
        // BT/USB never momentarily blasts 100% before the 1 s route poll fires.
        mixer2.headphones = true;
        reconcile_onboard_jack_with(&mut mixer2, &mut state2, &dir2, &persister2, false, false, true);
        assert_eq!(mixer2.boost_db, 0.0);
        assert!(
            (mixer2.level() - 0.40).abs() < 1e-4,
            "inactive-onboard HP insert with saved speaker must pre-stage 40% cap, got {}",
            mixer2.level()
        );
        // Disconnect BT/USB and return to onboard: unsaved headphone side stays capped at 40%.
        reconcile_onboard_jack_with(&mut mixer2, &mut state2, &dir2, &persister2, true, true, true);
        assert!(
            (mixer2.level() - 0.40).abs() < 1e-4,
            "first-ever HP returning from external output must cap at 40%, got {}",
            mixer2.level()
        );
        assert_eq!(mixer2.boost_db, 0.0);

        // Saved quiet headphone level (15%) is also pre-staged cleanly on inactive-onboard
        // jack reinsert instead of leaving hardware at a loud level.
        persister2.save_headphone_volume(SavedVolume::new(15, false));
        persister2.flush();
        mixer2.set_onboard(0.90).unwrap();
        reconcile_onboard_jack_with(&mut mixer2, &mut state2, &dir2, &persister2, false, false, true);
        assert!(
            (mixer2.level() - 0.15).abs() < 1e-4,
            "inactive-onboard HP reinsert must pre-stage saved 15% level, got {}",
            mixer2.level()
        );

        // 7. Startup Line Out calibration only runs before boot volume has been stamped,
        //    so a mid-session system-ui restart preserves analog-first Line Out attenuation.
        assert!(should_run_boot_line_out(false));
        assert!(!should_run_boot_line_out(true));

        let _ = fs::remove_dir_all(&dir2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bluetooth_device_muted_before_a_restart_comes_back_to_its_level() {
        let dir = std::env::temp_dir().join(format!("gizlet-bt-muted-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("bluetooth-muted");
        let mac = "00:11:22:33:44:55";
        let headset = AudioTarget::Bluetooth(mac.into());
        let mut state = VolumeState::default();
        hydrate_bluetooth_mute(&mut state, &headset, &file);
        assert_eq!(state.muted_step_for(&headset), None, "nothing kept");
        // Muted at 40% by the host proxy, or before this service restarted.
        device_levels::keep_bluetooth_muted(&file, mac, SavedVolume::new(40, true));
        hydrate_bluetooth_mute(&mut state, &AudioTarget::Speaker, &file);
        assert_eq!(state.muted_step_for(&AudioTarget::Speaker), None, "only the device it names");
        hydrate_bluetooth_mute(&mut state, &headset, &file);
        assert_eq!(state.muted_step_for(&headset), Some(8));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn resolves_volume_device_symlink_and_board_names() {
        let dir = std::env::temp_dir().join(format!("gizlet-vol-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let event_node = dir.join("event3");
        let link = dir.join("gizlet-volume-keys");
        fs::write(&event_node, b"").unwrap();
        std::os::unix::fs::symlink(&event_node, &link).unwrap();
        let expected = fs::canonicalize(&event_node).unwrap();

        // When no explicit path is passed (--system-ui), fall back to the udev symlink.
        assert_eq!(resolve_volume_device(None, &link), Some(expected.clone()));
        assert_eq!(resolve_volume_device(None, &dir.join("missing")), None);
        assert_eq!(resolve_volume_device(Some(&event_node), &dir.join("missing")), Some(expected.clone()));

        assert!(is_dedicated_volume_device("gpio-keys-vol", None, None));
        assert!(is_dedicated_volume_device("gpio-keys-volume", None, None));
        assert!(is_dedicated_volume_device("gpio-keys", Some(&expected), Some(&expected)));
        assert!(is_dedicated_volume_device("5070800.lradc", Some(&expected), Some(&expected)));
        assert!(!is_dedicated_volume_device("gpio-keys-lid", None, Some(&expected)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_watch_reapplies_unity_when_hw_sink_appears_after_delayed_wireplumber() {
        let mut watch = OutputWatch::default();
        // PipeWire starts before WirePlumber: only the filter-chain boost sink exists.
        let boost_only = pipewire::OnboardNodes {
            hw_id: None,
            boost_id: Some(50),
        };
        watch.seed(ActiveOutput::Onboard, boost_only);

        // Repeat probe with only boost sink still present does not re-trigger unity.
        let (tr, needs) = watch.apply_probe(ActiveOutput::Onboard, boost_only);
        assert!(tr.is_none());
        assert_eq!(needs, None);

        // WirePlumber finishes ALSA discovery later and publishes gizlet_hw_onboard (id 61).
        let with_hw = pipewire::OnboardNodes {
            hw_id: Some(61),
            boost_id: Some(50),
        };
        let (tr, needs) = watch.apply_probe(ActiveOutput::Onboard, with_hw);
        assert!(tr.is_none());
        assert_eq!(needs, Some(with_hw));
        watch.mark_unity_enforced(with_hw);

        // Steady state with same IDs does not re-trigger unity.
        assert_eq!(watch.apply_probe(ActiveOutput::Onboard, with_hw).1, None);

        // Hardware sink suspended (profile off) and later recreated with new node ID 74.
        assert_eq!(watch.apply_probe(ActiveOutput::Onboard, boost_only).1, None);
        let recreated = pipewire::OnboardNodes {
            hw_id: Some(74),
            boost_id: Some(50),
        };
        assert_eq!(watch.apply_probe(ActiveOutput::Onboard, recreated).1, Some(recreated));
    }

    #[test]
    fn launch_grab_does_not_replay_launch_button_into_new_app() {
        const BTN_EAST: u16 = 0x131;
        // FN menu grab preserves existing behavior: A held at grab and released before ungrab replays.
        let menu_held = grab_held_keys(vec![BTN_EAST], true);
        assert_eq!(resync_released_keys(&menu_held, &[]), vec![BTN_EAST]);

        // Launch overlay grab does not record held keys, so releasing A never replays into the new app.
        let launch_held = grab_held_keys(vec![BTN_EAST], false);
        assert!(resync_released_keys(&launch_held, &[]).is_empty());

        // Even if a device was already grabbed with held keys pending, grab_for_launch clears them.
        let mut dev = pad_device();
        dev.grabbed = true;
        dev.held_at_grab = vec![BTN_EAST];
        dev.grab_for_launch();
        assert!(dev.held_at_grab.is_empty());
    }

    #[test]
    fn unknown_control_verb_extracts_and_sanitizes_first_token() {
        assert_eq!(unknown_control_verb("desktop io.gizlet.xfce 1234"), "desktop");
        assert_eq!(unknown_control_verb("  future-cmd\tsecret-arg"), "future-cmd");
        assert_eq!(unknown_control_verb("   "), "");
        let long = format!("{} arg", "a".repeat(64));
        assert_eq!(unknown_control_verb(&long).len(), 32);
        assert_eq!(unknown_control_verb("bad\x07verb rest"), "bad verb");
    }

    #[test]
    fn fn_device_events_preserve_edge_order_raw_press_and_paired_resync_skips() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut dev = pad_device();
        dev.home = Some(true);
        let mut deb = FnDebounce::default();

        // Poll #1: real BTN_MODE press opens menu.
        let mut ev1 = Events::default();
        dev.event(&key_event(BTN_MODE, 1), &mut ev1);
        assert!(ev1.fn_pressed);
        assert_eq!(ev1.fn_edges, vec![FnEdge::Press]);
        assert!(dev.home_down());
        assert!(deb.apply(&ev1.fn_edges, t0));

        // Poll #2: single-batch [UP, DOWN, UP] bounce keeps fn_pressed true for
        // probe_home while FnDebounce suppresses the toggle.
        let mut ev2 = Events::default();
        for (code, val) in [(BTN_MODE, 0), (BTN_MODE, 1), (BTN_MODE, 0)] {
            dev.event(&key_event(code, val), &mut ev2);
        }
        assert!(ev2.fn_pressed, "raw fn_pressed stays true so probe_home never misclassifies as EVIOCGRAB");
        assert_eq!(ev2.fn_edges, vec![FnEdge::Release, FnEdge::Press, FnEdge::Release]);
        assert!(!dev.home_down());
        assert!(!deb.apply(&ev2.fn_edges, t0 + ms(25)));

        // Self-replayed resync (1 then 0) is skipped as a pair and does not arm cooldown.
        dev.skip_home = 1;
        let mut ev_resync = Events::default();
        dev.event(&key_event(BTN_MODE, 1), &mut ev_resync);
        dev.event(&key_event(BTN_MODE, 0), &mut ev_resync);
        assert!(!ev_resync.fn_pressed);
        assert!(ev_resync.fn_edges.is_empty());
        assert_eq!(dev.skip_home, 0);
        assert_eq!(dev.skip_home_release, 0);
        assert!(!deb.apply(&ev_resync.fn_edges, t0 + ms(210)));

        // After 200 ms from the last real release (t0 + 25 ms), a dual-code BT
        // press (BTN_MODE + KEY_HOMEPAGE) emits only one Press and one Release.
        let mut ev3 = Events::default();
        for (code, val) in [
            (BTN_MODE, 1),
            (KEY_HOMEPAGE, 1),
            (BTN_MODE, 0),
            (KEY_HOMEPAGE, 0),
        ] {
            dev.event(&key_event(code, val), &mut ev3);
        }
        assert!(ev3.fn_pressed);
        assert_eq!(ev3.fn_edges, vec![FnEdge::Press, FnEdge::Release]);
        assert!(deb.apply(&ev3.fn_edges, t0 + ms(225)));
    }
}
