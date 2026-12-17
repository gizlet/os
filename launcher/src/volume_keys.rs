use crate::audio_volume::{AudioVolume, VolumeLevel};
use crate::osd::{
    linux::{HardwareOsd, OsdInfo}, Animator, Canvas, Layout, OutputKind, Phase, VolumeOsd,
};
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Instant;

const FEEDBACK: &[u8] = b"gizlet-launcher-volume";
const CMD_SOCKET: &[u8] = b"gizlet-volume-cmd";
const EV_KEY: u16 = 1;
const KEY_MUTE: u16 = 113;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;

const EV_SW: u8 = 0x05;
const SW_HEADPHONE_INSERT: usize = 0x02;
const IOC_READ: u32 = 2;

const fn ioc_read(ty: u8, nr: u8, size: usize) -> libc::c_ulong {
    (((IOC_READ) << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
}

const EVIOCGBIT_SW_8: libc::c_ulong = ioc_read(b'E', 0x20 + EV_SW, 8);
const EVIOCGSW_8: libc::c_ulong = ioc_read(b'E', 0x1b, 8);

pub fn feedback_socket() -> io::Result<UnixDatagram> {
    let socket = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(FEEDBACK)?)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

pub fn latest_step(socket: &UnixDatagram) -> Option<u8> {
    let mut latest = None;
    let mut packet = [0; 2];
    while let Ok(size) = socket.recv(&mut packet) {
        if size == 1 && packet[0] <= 20 {
            latest = Some(packet[0]);
        }
    }
    latest
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Up,
    Down,
    Mute,
    /// Muted, or not, whatever it is now: an app's `device.set_muted`, through the system UI
    /// service. Muting remembers the level as the Mute key does.
    SetMuted(bool),
}

pub fn key_action(event: &libc::input_event) -> Option<KeyAction> {
    match (event.type_, event.code, event.value) {
        (EV_KEY, KEY_VOLUMEUP, 1 | 2) => Some(KeyAction::Up),
        (EV_KEY, KEY_VOLUMEDOWN, 1 | 2) => Some(KeyAction::Down),
        // Mute toggles only on press (ignore autorepeat).
        (EV_KEY, KEY_MUTE, 1) => Some(KeyAction::Mute),
        _ => None,
    }
}

pub fn cmd_action(byte: u8) -> Option<KeyAction> {
    match byte {
        b'U' | b'u' => Some(KeyAction::Up),
        b'D' | b'd' => Some(KeyAction::Down),
        b'M' | b'm' => Some(KeyAction::Mute),
        _ => None,
    }
}

/// Tracks volume and remembered pre-mute step scoped to the active audio target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioTarget {
    Speaker,
    Headphone,
    Usb(String),
    Bluetooth(String),
}

impl AudioTarget {
    pub fn usb_target(card: u32, usbid: &str) -> Self {
        Self::Usb(format!("{card}:{usbid}"))
    }

    /// Extracts the `vid:pid` portion from a USB target (`"<card>:<vid>:<pid>"`
    /// or bare `"<vid>:<pid>"`).
    pub fn usb_id(&self) -> Option<&str> {
        let Self::Usb(raw) = self else { return None };
        let stripped = raw
            .split_once(':')
            .filter(|(head, tail)| !head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()) && tail.contains(':'))
            .map_or(raw.as_str(), |(_, tail)| tail);
        Some(stripped)
    }

    pub fn output_kind(&self) -> OutputKind {
        match self {
            Self::Speaker => OutputKind::Speaker,
            Self::Headphone | Self::Usb(_) => OutputKind::Headphone,
            Self::Bluetooth(_) => OutputKind::Bluetooth,
        }
    }
}

#[derive(Default)]
pub struct VolumeState {
    muted: Option<(AudioTarget, u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Applied {
    /// Step written to the audio mixer (0 while muted).
    pub mixer_step: u8,
    /// Step displayed on the OSD bar (retains remembered level while muted).
    pub display_step: u8,
    pub muted: bool,
}

impl VolumeState {
    /// Hydrates remembered mute state (e.g. after boot restoration or USB replug).
    pub fn restore_muted(&mut self, target: AudioTarget, step: u8) {
        if step > 0 {
            self.muted = Some((target, step.min(20)));
        }
    }

    /// Returns the remembered pre-mute step (1–20) if `target` is currently muted.
    pub fn muted_step_for(&self, target: &AudioTarget) -> Option<u8> {
        self.muted
            .as_ref()
            .and_then(|(t, step)| (t == target).then_some(*step))
    }

    pub fn apply(
        &mut self,
        mixer: &mut dyn VolumeLevel,
        target: &AudioTarget,
        actions: impl IntoIterator<Item = KeyAction>,
    ) -> Result<Applied, String> {
        let current = mixer.get().ok_or("cannot read mixer level")?;
        let current_step = (current * 20.0).round().clamp(0.0, 20.0) as u8;
        // Clear remembered mute state if the routed audio output changed or if
        // volume was raised externally (e.g. Launcher Settings).
        if let Some((muted_target, _)) = &self.muted {
            if muted_target != target || current_step > 0 {
                self.muted = None;
            }
        }

        let mut step = self.muted.as_ref().map_or(current_step, |(_, s)| *s);
        let mut muted = self.muted.is_some();

        for action in actions {
            match action {
                KeyAction::Up => {
                    muted = false;
                    step = step.saturating_add(1).min(20);
                }
                KeyAction::Down => {
                    // Keep muted when stepping down so Vol- never unexpectedly
                    // unmutes audio; reaching 0% clears the remembered level.
                    step = step.saturating_sub(1);
                    if step == 0 {
                        muted = false;
                    }
                }
                KeyAction::Mute => {
                    muted = !muted;
                }
                KeyAction::SetMuted(on) => {
                    muted = on;
                }
            }
        }

        self.muted = muted.then(|| (target.clone(), step));
        let mixer_step = if muted { 0 } else { step };
        mixer.set(f32::from(mixer_step) / 20.0)?;
        Ok(Applied { mixer_step, display_step: step, muted })
    }
}

/// Queries the kernel headphone-jack switch without spawning `amixer` or
/// keeping an unread evdev client descriptor open while idle.
#[derive(Default)]
pub struct JackSwitch {
    path: Option<PathBuf>,
    probed: bool,
}

impl JackSwitch {
    fn find_jack() -> Option<PathBuf> {
        let entries = fs::read_dir("/dev/input").ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with("event") {
                continue;
            }
            let path = entry.path();
            let Ok(file) = File::open(&path) else {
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

    fn query(path: &PathBuf) -> Option<bool> {
        let file = File::open(path).ok()?;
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

pub fn detect_target(jack: &mut JackSwitch) -> AudioTarget {
    if let Some(pcm) = crate::bluetooth::active_routed_pcm() {
        AudioTarget::Bluetooth(pcm.path)
    } else if let crate::audio_route::Route::Usb(usb) = crate::audio_route::read_file() {
        AudioTarget::usb_target(usb.card, &usb.usbid)
    } else if jack.headphones_inserted() {
        AudioTarget::Headphone
    } else {
        AudioTarget::Speaker
    }
}

struct OsdShared {
    latest: Option<VolumeOsd>,
    seq: u64,
    /// The FN menu, drawn over the whole screen; while it is up the capsule waits.
    menu: Option<Arc<Canvas>>,
    menu_seq: u64,
    /// What the kernel last said about the overlay and the screen.
    info: Option<OsdInfo>,
    stop: bool,
}

/// Dedicated animation thread driving `/dev/gizlet-osd` at 60 Hz during fades
/// and sleeping with zero wakeups while idle. The overlay has one owner at a
/// time, so the thread opens it when a key wakes the capsule or the FN menu
/// shows, and closes it once the capsule has faded out and no menu is up: an
/// app's install confirmation can show meanwhile (`gizlet_launcher::confirm`),
/// and while that holds it the volume still changes without the capsule.
pub struct OsdController {
    shared: Arc<(Mutex<OsdShared>, Condvar)>,
    thread: Option<thread::JoinHandle<()>>,
}

impl OsdController {
    pub fn spawn() -> Option<Self> {
        if !std::path::Path::new(OSD_DEVICE).exists() {
            return None;
        }
        // What the screen is, read now and let go: the overlay is opened again only while it shows.
        let info = HardwareOsd::open_if_present().ok().flatten().and_then(|mut hw| hw.refresh_info().ok());
        let shared = Arc::new((
            Mutex::new(OsdShared { latest: None, seq: 0, menu: None, menu_seq: 0, info, stop: false }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("gizlet-vol-osd".into())
            .spawn(move || osd_worker(worker_shared))
            .ok()?;
        Some(Self { shared, thread: Some(handle) })
    }

    pub fn show(&self, osd: VolumeOsd) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.latest = Some(osd);
        guard.seq = guard.seq.wrapping_add(1);
        cv.notify_one();
    }

    /// Shows FRAME over the whole screen, or takes the menu away with `None`.
    pub fn menu(&self, frame: Option<Arc<Canvas>>) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.menu = frame;
        guard.menu_seq = guard.menu_seq.wrapping_add(1);
        cv.notify_one();
    }

    /// The screen's size when the overlay can cover all of it (a kernel from
    /// this release on); `None` on older kernels, whose overlay only fits the
    /// capsule, or before the display is up.
    pub fn full_screen(&self) -> Option<(u32, u32)> {
        let valid = |info: OsdInfo| -> Option<(u32, u32)> {
            let (w, h) = (info.crtc_w & !3, info.crtc_h & !3);
            (w >= 160 && h >= 120 && info.max_w >= w && info.max_h >= h).then_some((w, h))
        };
        let (lock, _) = &*self.shared;
        if let Some(size) = lock.lock().unwrap_or_else(|e| e.into_inner()).info.and_then(valid) {
            return Some(size);
        }
        // Re-query once if the display was not active yet when the service started.
        let fresh = HardwareOsd::open_if_present()
            .ok()
            .flatten()
            .and_then(|mut hw| hw.refresh_info().ok())?;
        lock.lock().unwrap_or_else(|e| e.into_inner()).info = Some(fresh);
        valid(fresh)
    }
}

impl Drop for OsdController {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.stop = true;
            cv.notify_one();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

const OSD_DEVICE: &str = "/dev/gizlet-osd";

/// The overlay, or None while it is missing or another program holds it.
fn open_osd(busy_logged: &mut bool) -> Option<HardwareOsd> {
    match HardwareOsd::open_if_present() {
        Ok(hw) => {
            *busy_logged = false;
            hw
        }
        Err(error) if error.raw_os_error() == Some(libc::EBUSY) => {
            if !*busy_logged {
                eprintln!("volume keys: the overlay is in use (an install confirmation); changing the volume without the capsule");
                *busy_logged = true;
            }
            None
        }
        Err(error) => {
            eprintln!("volume keys: hardware OSD unavailable: {error}");
            None
        }
    }
}

fn osd_worker(shared: Arc<(Mutex<OsdShared>, Condvar)>) {
    let mut hw: Option<HardwareOsd> = None;
    let mut busy_logged = false;
    let mut anim = Animator::new(Instant::now());
    let mut seen_seq = 0u64;
    let mut layout: Option<Layout> = None;
    let mut canvas: Option<Canvas> = None;
    let mut rendered: Option<(u32, u32, VolumeOsd)> = None;
    let mut last_committed: Option<(u64, u8, i32)> = None;
    let mut hw_visible = false;
    let mut menu_seen = 0u64;
    let mut menu_up = false;

    loop {
        let (osd_state, new_event, stop, menu) = {
            let (lock, cv) = &*shared;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !guard.stop && guard.seq == seen_seq && guard.menu_seq == menu_seen && (menu_up || anim.phase() == Phase::Idle) {
                guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            let stop = guard.stop;
            let new_event = guard.seq != seen_seq;
            if new_event {
                seen_seq = guard.seq;
            }
            let menu = (guard.menu_seq != menu_seen).then(|| {
                menu_seen = guard.menu_seq;
                guard.menu.clone()
            });
            (guard.latest, new_event, stop, menu)
        };

        if stop {
            if let Some(dev) = hw.as_mut() {
                let _ = dev.hide();
            }
            return;
        }

        // The FN menu: the whole screen while it is up, the capsule after.
        if let Some(menu) = menu {
            match menu {
                Some(frame) => 'shown: {
                    if hw.is_none() {
                        hw = open_osd(&mut busy_logged);
                        last_committed = None;
                        hw_visible = false;
                    }
                    let Some(dev) = hw.as_mut() else {
                        // Held by an install confirmation: no menu over it.
                        menu_up = false;
                        break 'shown;
                    };
                    let full = Layout {
                        crtc_w: frame.w,
                        crtc_h: frame.h,
                        win_x: 0,
                        win_y: 0,
                        win_w: frame.w,
                        win_h: frame.h,
                        scale: 1.0,
                        pill_x: 0.0,
                        pill_y: 0.0,
                        pill_w: 0.0,
                        pill_h: 0.0,
                        slide_px: 0.0,
                    };
                    if let Err(error) = dev.present(&full, &frame, 255, 0) {
                        eprintln!("system ui: menu commit failed: {error}");
                    }
                    menu_up = true;
                    hw_visible = true;
                }
                None => {
                    if let (true, Some(dev)) = (menu_up, hw.as_mut()) {
                        let _ = dev.hide();
                        hw_visible = false;
                    }
                    menu_up = false;
                    anim = Animator::new(Instant::now());
                    rendered = None;
                    last_committed = None;
                }
            }
            if let Some(Ok(info)) = hw.as_mut().map(|dev| dev.refresh_info()) {
                let (lock, _) = &*shared;
                lock.lock().unwrap_or_else(|e| e.into_inner()).info = Some(info);
            }
        }
        if menu_up {
            // The menu shows the volume itself.
            continue;
        }

        let now = Instant::now();
        if new_event {
            let was_idle = anim.phase() == Phase::Idle;
            if hw.is_none() {
                hw = open_osd(&mut busy_logged);
                last_committed = None;
                hw_visible = false;
            }
            let Some(dev) = hw.as_mut() else {
                // Missing or held by an install confirmation: the volume changed, without the capsule.
                anim = Animator::new(now);
                continue;
            };
            if was_idle || layout.is_none() {
                if let Ok(info) = dev.refresh_info() {
                    {
                        let (lock, _) = &*shared;
                        lock.lock().unwrap_or_else(|e| e.into_inner()).info = Some(info);
                    }
                    let next_layout = Layout::for_screen(info.crtc_w, info.crtc_h, info.max_w, info.max_h);
                    if next_layout.map(|l| (l.win_w, l.win_h, l.win_x, l.win_y))
                        != layout.map(|l| (l.win_w, l.win_h, l.win_x, l.win_y))
                    {
                        layout = next_layout;
                        canvas = layout.map(|l| Canvas::new(l.win_w, l.win_h));
                        rendered = None;
                        last_committed = None;
                    }
                }
            }
            anim.trigger(now);
        }

        let (Some(dev), Some(cur_layout)) = (hw.as_mut(), layout) else {
            // Display not active yet (crtc_w == 0), or no overlay: wait for the next event.
            anim = Animator::new(now);
            hw = None;
            continue;
        };

        let frame = anim.advance(now, cur_layout.slide_px);
        let mut commit_elapsed = std::time::Duration::ZERO;
        if frame.visible {
            if let (Some(osd), Some(buf)) = (osd_state, canvas.as_mut()) {
                let key = (cur_layout.win_w, cur_layout.win_h, osd);
                if rendered != Some(key) {
                    crate::osd::render_volume_osd(buf, &cur_layout, osd);
                    rendered = Some(key);
                    last_committed = None;
                }
                let dy = frame.offset_y.round() as i32;
                let commit_key = (seen_seq, frame.alpha, dy);
                if last_committed != Some(commit_key) {
                    let started = Instant::now();
                    if let Err(error) = dev.present(&cur_layout, buf, frame.alpha, dy) {
                        eprintln!("volume keys: OSD commit failed: {error}");
                    } else {
                        hw_visible = true;
                        last_committed = Some(commit_key);
                    }
                    commit_elapsed = started.elapsed();
                }
            }
        } else if hw_visible {
            let _ = dev.hide();
            hw_visible = false;
            last_committed = None;
        }

        if anim.phase() == Phase::Idle {
            // Faded out, and no menu: let the overlay go until the next key.
            hw = None;
            hw_visible = false;
            last_committed = None;
            continue;
        }

        if let Some(wait) = frame.next_wait {
            let remaining = wait.saturating_sub(commit_elapsed);
            if !remaining.is_zero() {
                let (lock, cv) = &*shared;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.stop && guard.seq == seen_seq {
                    let _ = cv.wait_timeout(guard, remaining);
                }
            }
        }
    }
}

/// The socket the Launcher sends volume changes to (`U`, `D`, `M`).
pub fn bind_cmd_socket() -> Option<UnixDatagram> {
    let addr = SocketAddr::from_abstract_name(CMD_SOCKET).ok()?;
    let sock = UnixDatagram::bind_addr(&addr).ok()?;
    let _ = sock.set_nonblocking(true);
    Some(sock)
}

fn apply_volume_actions(
    actions: impl Iterator<Item = KeyAction>,
    mixer: &mut Option<AudioVolume>,
    jack: &mut JackSwitch,
    state: &mut VolumeState,
    osd: &mut Option<OsdController>,
    sender: &UnixDatagram,
    address: &SocketAddr,
) -> io::Result<()> {
    let mut actions = actions.peekable();
    if actions.peek().is_none() {
        return Ok(());
    }
    if mixer.is_none() {
        *mixer = Some(AudioVolume::detect().map_err(|missing| io::Error::other(format!("mixer: {missing:?}")))?);
    }
    let target = detect_target(jack);
    match state.apply(mixer.as_mut().unwrap(), &target, actions) {
        Ok(applied) => {
            let _ = sender.send_to_addr(&[applied.mixer_step], address);
            if osd.is_none() && std::path::Path::new(OSD_DEVICE).exists() {
                *osd = OsdController::spawn();
            }
            if let Some(controller) = osd.as_ref() {
                controller.show(VolumeOsd {
                    step: applied.display_step,
                    muted: applied.muted,
                    output: target.output_kind(),
                });
            }
        }
        Err(error) => eprintln!("volume keys: {error}"),
    }
    Ok(())
}

/// Sends the volume step to the Launcher, which shows it on its own slider.
pub struct Feedback {
    sender: UnixDatagram,
    address: SocketAddr,
}

impl Feedback {
    pub fn new() -> io::Result<Feedback> {
        let sender = UnixDatagram::unbound()?;
        sender.set_nonblocking(true)?;
        Ok(Feedback { sender, address: SocketAddr::from_abstract_name(FEEDBACK)? })
    }

    pub fn send(&self, step: u8) {
        let _ = self.sender.send_to_addr(&[step], &self.address);
    }
}

/// The volume keys alone, without the system menu or background audio: the
/// Launcher runs the system UI service instead (`--system-ui`).
pub fn listen(path: &str) -> io::Result<()> {
    let device = if path == "-" { None } else { Some(File::open(path)?) };
    let cmd_sock = bind_cmd_socket();
    if device.is_none() && cmd_sock.is_none() {
        return Err(io::Error::new(io::ErrorKind::AddrInUse, "volume-keys already running"));
    }
    let sender = UnixDatagram::unbound()?;
    sender.set_nonblocking(true)?;
    let address = SocketAddr::from_abstract_name(FEEDBACK)?;
    let mut osd = OsdController::spawn();
    let mut jack = JackSwitch::default();
    let mut state = VolumeState::default();
    let mut mixer = None;
    let mut events: [libc::input_event; 64] = unsafe { std::mem::zeroed() };
    let mut cmd_buf = [0u8; 64];

    loop {
        let mut pollfds = Vec::with_capacity(2);
        let dev_idx = device.as_ref().map(|d| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd { fd: d.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            idx
        });
        let cmd_idx = cmd_sock.as_ref().map(|s| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            idx
        });
        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as _, -1) };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }

        if let Some(idx) = dev_idx {
            if pollfds[idx].revents != 0 {
                let d = device.as_ref().unwrap();
                let size = unsafe { libc::read(d.as_raw_fd(), events.as_mut_ptr().cast(), std::mem::size_of_val(&events)) };
                if size < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                } else if size == 0 {
                    return Ok(());
                } else {
                    let count = size as usize / std::mem::size_of::<libc::input_event>();
                    apply_volume_actions(
                        events[..count].iter().filter_map(key_action),
                        &mut mixer,
                        &mut jack,
                        &mut state,
                        &mut osd,
                        &sender,
                        &address,
                    )?;
                }
            }
        }

        if let Some(idx) = cmd_idx {
            if pollfds[idx].revents != 0 {
                let sock = cmd_sock.as_ref().unwrap();
                while let Ok(n) = sock.recv(&mut cmd_buf) {
                    apply_volume_actions(
                        cmd_buf[..n].iter().copied().filter_map(cmd_action),
                        &mut mixer,
                        &mut jack,
                        &mut state,
                        &mut osd,
                        &sender,
                        &address,
                    )?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mixer(f32);
    impl VolumeLevel for Mixer {
        fn get(&mut self) -> Option<f32> { Some(self.0) }
        fn set(&mut self, level: f32) -> Result<(), String> {
            self.0 = level;
            Ok(())
        }
    }

    fn ev(kind: u16, code: u16, value: i32) -> libc::input_event {
        let mut event: libc::input_event = unsafe { std::mem::zeroed() };
        event.type_ = kind;
        event.code = code;
        event.value = value;
        event
    }

    #[test]
    fn taps_and_repeats_move_only_the_system_volume() {
        let mut mixer = Mixer(0.452);
        let mut state = VolumeState::default();
        let target = AudioTarget::Speaker;
        let events = [
            ev(EV_KEY, KEY_VOLUMEUP, 1), ev(EV_KEY, KEY_VOLUMEUP, 2), ev(EV_KEY, KEY_VOLUMEUP, 0),
            ev(EV_KEY, KEY_VOLUMEDOWN, 1), ev(EV_KEY, 116, 1), ev(0, KEY_VOLUMEUP, 1),
        ];
        let applied = state.apply(&mut mixer, &target, events.iter().filter_map(key_action)).unwrap();
        assert_eq!(applied, Applied { mixer_step: 10, display_step: 10, muted: false });

        mixer.0 = 1.0;
        let applied = state.apply(&mut mixer, &target, [KeyAction::Up, KeyAction::Up, KeyAction::Down]).unwrap();
        assert_eq!(applied.mixer_step, 19);

        mixer.0 = 0.05;
        let applied = state.apply(&mut mixer, &target, [KeyAction::Down, KeyAction::Down]).unwrap();
        assert_eq!(applied, Applied { mixer_step: 0, display_step: 0, muted: false });
        assert_eq!(mixer.0, 0.0);

        let applied = state.apply(&mut mixer, &target, [KeyAction::Up]).unwrap();
        assert_eq!(applied, Applied { mixer_step: 1, display_step: 1, muted: false });
    }

    #[test]
    fn an_app_mutes_and_unmutes_whatever_it_was_and_the_keys_go_on_from_there() {
        let mut mixer = Mixer(0.65);
        let mut state = VolumeState::default();
        let spk = AudioTarget::Speaker;
        // Asked twice, it stays muted, remembering 65%.
        for _ in 0..2 {
            let muted = state.apply(&mut mixer, &spk, [KeyAction::SetMuted(true)]).unwrap();
            assert_eq!(muted, Applied { mixer_step: 0, display_step: 13, muted: true });
            assert_eq!(mixer.0, 0.0);
        }
        // The Mute key unmutes it to 65%, as after its own press.
        let unmuted = state.apply(&mut mixer, &spk, [KeyAction::Mute]).unwrap();
        assert_eq!(unmuted, Applied { mixer_step: 13, display_step: 13, muted: false });
        // Unmuting what plays changes nothing.
        let same = state.apply(&mut mixer, &spk, [KeyAction::SetMuted(false)]).unwrap();
        assert_eq!(same, Applied { mixer_step: 13, display_step: 13, muted: false });
        // Muted by an app, Vol+ unmutes a step up, not from 0.
        state.apply(&mut mixer, &spk, [KeyAction::SetMuted(true)]).unwrap();
        let raised = state.apply(&mut mixer, &spk, [KeyAction::Up]).unwrap();
        assert_eq!(raised, Applied { mixer_step: 14, display_step: 14, muted: false });
        // And an app unmutes what the Mute key muted, to its level.
        state.apply(&mut mixer, &spk, [KeyAction::Mute]).unwrap();
        let back = state.apply(&mut mixer, &spk, [KeyAction::SetMuted(false)]).unwrap();
        assert_eq!(back, Applied { mixer_step: 14, display_step: 14, muted: false });
    }

    #[test]
    fn mute_remembers_volume_and_vol_up_unmutes() {
        let mut mixer = Mixer(0.65);
        let mut state = VolumeState::default();
        let spk = AudioTarget::Speaker;

        // Mute press ignores repeat (`value = 2`) and remembers step 13 (65%).
        let events = [ev(EV_KEY, KEY_MUTE, 1), ev(EV_KEY, KEY_MUTE, 2), ev(EV_KEY, KEY_MUTE, 0)];
        let muted = state.apply(&mut mixer, &spk, events.iter().filter_map(key_action)).unwrap();
        assert_eq!(muted, Applied { mixer_step: 0, display_step: 13, muted: true });
        assert_eq!(mixer.0, 0.0);

        // Pressing Mute again restores step 13 (65%).
        let unmuted = state.apply(&mut mixer, &spk, [KeyAction::Mute]).unwrap();
        assert_eq!(unmuted, Applied { mixer_step: 13, display_step: 13, muted: false });
        assert!((mixer.0 - 0.65).abs() < 1e-4);

        // Muting again, then pressing Vol+ unmutes and steps up to 14 (70%).
        let _ = state.apply(&mut mixer, &spk, [KeyAction::Mute]).unwrap();
        let raised = state.apply(&mut mixer, &spk, [KeyAction::Up]).unwrap();
        assert_eq!(raised, Applied { mixer_step: 14, display_step: 14, muted: false });
        assert!((mixer.0 - 0.70).abs() < 1e-4);

        // If external Settings raises volume while muted, stale mute state clears.
        let _ = state.apply(&mut mixer, &spk, [KeyAction::Mute]).unwrap();
        mixer.0 = 0.50;
        let synced = state.apply(&mut mixer, &spk, [KeyAction::Up]).unwrap();
        assert_eq!(synced, Applied { mixer_step: 11, display_step: 11, muted: false });
    }

    #[test]
    fn switching_output_clears_remembered_mute_volume() {
        let mut mixer = Mixer(0.65);
        let mut state = VolumeState::default();
        let spk = AudioTarget::Speaker;
        let bt = AudioTarget::Bluetooth("bluealsa:DEV=AA:BB:CC:DD:EE:FF".into());

        // Mute speaker at 65% (step 13).
        let muted = state.apply(&mut mixer, &spk, [KeyAction::Mute]).unwrap();
        assert_eq!(muted, Applied { mixer_step: 0, display_step: 13, muted: true });

        // Switch to Bluetooth output whose current volume is 0%, then press Vol+.
        // Must start from 0% -> 5% (step 1), never restoring speaker's 65% -> 70%.
        mixer.0 = 0.0;
        let bt_up = state.apply(&mut mixer, &bt, [KeyAction::Up]).unwrap();
        assert_eq!(bt_up, Applied { mixer_step: 1, display_step: 1, muted: false });
        assert!((mixer.0 - 0.05).abs() < 1e-4);

        // Same across headphone jack insertion, USB Audio, or a different Bluetooth speaker.
        let usb = AudioTarget::Usb("1:3302:29e3".into());
        assert_eq!(usb.output_kind(), OutputKind::Headphone);
        let _ = state.apply(&mut mixer, &usb, [KeyAction::Mute]).unwrap();
        let hp = AudioTarget::Headphone;
        mixer.0 = 0.0;
        let hp_up = state.apply(&mut mixer, &hp, [KeyAction::Up]).unwrap();
        assert_eq!(hp_up, Applied { mixer_step: 1, display_step: 1, muted: false });
    }

    #[test]
    fn maps_bt_remote_and_keyboard_volume_datagram_commands() {
        let mut mixer = Mixer(0.25);
        let mut state = VolumeState::default();
        let target = AudioTarget::Speaker;
        let cmds: Vec<KeyAction> = b"UUXD\nM".iter().copied().filter_map(cmd_action).collect();
        assert_eq!(cmds, vec![KeyAction::Up, KeyAction::Up, KeyAction::Down, KeyAction::Mute]);
        let res = state.apply(&mut mixer, &target, cmds).unwrap();
        assert_eq!(res, Applied { mixer_step: 0, display_step: 6, muted: true });
    }

    #[test]
    fn restored_mute_survives_until_unmute_and_usb_id_strips_card_prefix() {
        let mut mixer = Mixer(0.0);
        let mut state = VolumeState::default();
        let usb = AudioTarget::usb_target(2, "3302:29e3");
        assert_eq!(usb.usb_id(), Some("3302:29e3"));
        assert_eq!(AudioTarget::Usb("05ac:110a".into()).usb_id(), Some("05ac:110a"));
        assert_eq!(AudioTarget::Speaker.usb_id(), None);

        state.restore_muted(usb.clone(), 9);
        assert_eq!(state.muted_step_for(&usb), Some(9));
        assert_eq!(state.muted_step_for(&AudioTarget::Speaker), None);

        // Pressing Mute unmutes directly to remembered step 9 (45%).
        let unmuted = state.apply(&mut mixer, &usb, [KeyAction::Mute]).unwrap();
        assert_eq!(unmuted, Applied { mixer_step: 9, display_step: 9, muted: false });
        assert!((mixer.0 - 0.45).abs() < 1e-4);
        assert_eq!(state.muted_step_for(&usb), None);
    }
}
