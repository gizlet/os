use super::{linux::AudioVolume, Level};
use gizlet_launcher::osd::{
    linux::HardwareOsd, Animator, Canvas, Layout, OutputKind, Phase, VolumeOsd,
};
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use gizlet_launcher::osd::linux::OsdInfo;
use std::thread;
use std::time::Instant;

const FEEDBACK: &[u8] = b"gizlet-launcher-volume";
pub(crate) const EV_KEY: u16 = 1;
pub(crate) const KEY_MUTE: u16 = 113;
pub(crate) const KEY_VOLUMEDOWN: u16 = 114;
pub(crate) const KEY_VOLUMEUP: u16 = 115;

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
pub(crate) enum KeyAction {
    Up,
    Down,
    Mute,
}

pub(crate) fn key_action(event: &libc::input_event) -> Option<KeyAction> {
    match (event.type_, event.code, event.value) {
        (EV_KEY, KEY_VOLUMEUP, 1 | 2) => Some(KeyAction::Up),
        (EV_KEY, KEY_VOLUMEDOWN, 1 | 2) => Some(KeyAction::Down),
        // Mute toggles only on press (ignore autorepeat).
        (EV_KEY, KEY_MUTE, 1) => Some(KeyAction::Mute),
        _ => None,
    }
}

/// Tracks volume and remembered pre-mute step scoped to the active audio target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AudioTarget {
    Speaker,
    Headphone,
    Bluetooth(String),
}

impl AudioTarget {
    pub(crate) fn output_kind(&self) -> OutputKind {
        match self {
            Self::Speaker => OutputKind::Speaker,
            Self::Headphone => OutputKind::Headphone,
            Self::Bluetooth(_) => OutputKind::Bluetooth,
        }
    }
}

#[derive(Default)]
pub(crate) struct VolumeState {
    muted: Option<(AudioTarget, u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    /// Step written to the audio mixer (0 while muted).
    pub(crate) mixer_step: u8,
    /// Step displayed on the OSD bar (retains remembered level while muted).
    pub(crate) display_step: u8,
    pub(crate) muted: bool,
}

impl VolumeState {
    pub(crate) fn apply(
        &mut self,
        mixer: &mut dyn Level,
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
pub(crate) struct JackSwitch {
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

    pub(crate) fn headphones_inserted(&mut self) -> bool {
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

pub(crate) fn detect_target(jack: &mut JackSwitch) -> AudioTarget {
    if let Some(pcm) = gizlet_launcher::bluetooth::active_routed_pcm() {
        AudioTarget::Bluetooth(pcm.path)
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
/// and sleeping with zero wakeups while idle.
pub(crate) struct OsdController {
    shared: Arc<(Mutex<OsdShared>, Condvar)>,
    thread: Option<thread::JoinHandle<()>>,
}

impl OsdController {
    pub(crate) fn spawn() -> Option<Self> {
        let mut hw = match HardwareOsd::open_if_present() {
            Ok(Some(hw)) => hw,
            Ok(None) => return None,
            Err(error) => {
                eprintln!("volume keys: hardware OSD unavailable: {error}");
                return None;
            }
        };
        let info = hw.refresh_info().ok();
        let shared = Arc::new((
            Mutex::new(OsdShared { latest: None, seq: 0, menu: None, menu_seq: 0, info, stop: false }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("gizlet-vol-osd".into())
            .spawn(move || osd_worker(hw, worker_shared))
            .ok()?;
        Some(Self { shared, thread: Some(handle) })
    }

    pub(crate) fn show(&self, osd: VolumeOsd) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.latest = Some(osd);
        guard.seq = guard.seq.wrapping_add(1);
        cv.notify_one();
    }

    /// Shows FRAME over the whole screen, or takes the menu away with `None`.
    pub(crate) fn menu(&self, frame: Option<Arc<Canvas>>) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.menu = frame;
        guard.menu_seq = guard.menu_seq.wrapping_add(1);
        cv.notify_one();
    }

    /// The screen's size when the overlay can cover all of it (a kernel from
    /// this release on); `None` on older kernels, whose overlay only fits the
    /// capsule, or before the display is up.
    pub(crate) fn full_screen(&self) -> Option<(u32, u32)> {
        let (lock, _) = &*self.shared;
        let info = lock.lock().unwrap_or_else(|e| e.into_inner()).info?;
        let (w, h) = (info.crtc_w & !3, info.crtc_h & !3);
        (w >= 160 && h >= 120 && info.max_w >= w && info.max_h >= h).then_some((w, h))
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

fn osd_worker(mut hw: HardwareOsd, shared: Arc<(Mutex<OsdShared>, Condvar)>) {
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
            let _ = hw.hide();
            return;
        }

        // The FN menu: the whole screen while it is up, the capsule after.
        if let Some(menu) = menu {
            match menu {
                Some(frame) => {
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
                    if let Err(error) = hw.present(&full, &frame, 255, 0) {
                        eprintln!("system ui: menu commit failed: {error}");
                    }
                    menu_up = true;
                    hw_visible = true;
                }
                None => {
                    if menu_up {
                        let _ = hw.hide();
                        hw_visible = false;
                    }
                    menu_up = false;
                    anim = Animator::new(Instant::now());
                    rendered = None;
                    last_committed = None;
                }
            }
            if let Ok(info) = hw.refresh_info() {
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
            if was_idle || layout.is_none() {
                if let Ok(info) = hw.refresh_info() {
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

        let Some(cur_layout) = layout else {
            // Display not active yet (crtc_w == 0); wait for next event.
            anim = Animator::new(now);
            continue;
        };

        let frame = anim.advance(now, cur_layout.slide_px);
        let mut commit_elapsed = std::time::Duration::ZERO;
        if frame.visible {
            if let (Some(osd), Some(buf)) = (osd_state, canvas.as_mut()) {
                let key = (cur_layout.win_w, cur_layout.win_h, osd);
                if rendered != Some(key) {
                    gizlet_launcher::osd::render_volume_osd(buf, &cur_layout, osd);
                    rendered = Some(key);
                    last_committed = None;
                }
                let dy = frame.offset_y.round() as i32;
                let commit_key = (seen_seq, frame.alpha, dy);
                if last_committed != Some(commit_key) {
                    let started = Instant::now();
                    if let Err(error) = hw.present(&cur_layout, buf, frame.alpha, dy) {
                        eprintln!("volume keys: OSD commit failed: {error}");
                    } else {
                        hw_visible = true;
                        last_committed = Some(commit_key);
                    }
                    commit_elapsed = started.elapsed();
                }
            }
        } else if hw_visible {
            let _ = hw.hide();
            hw_visible = false;
            last_committed = None;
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

/// `--volume-keys DEVICE`, as older base systems start it: the system UI
/// service, which handles the volume keys of DEVICE among its other work.
pub fn listen(path: &str) -> io::Result<()> {
    crate::sysui::service::run(Some(path))
}

/// Sends the volume step to the Launcher, which shows it on its own slider.
pub(crate) struct Feedback {
    sender: UnixDatagram,
    address: SocketAddr,
}

impl Feedback {
    pub(crate) fn new() -> io::Result<Feedback> {
        let sender = UnixDatagram::unbound()?;
        sender.set_nonblocking(true)?;
        Ok(Feedback { sender, address: SocketAddr::from_abstract_name(FEEDBACK)? })
    }

    pub(crate) fn send(&self, step: u8) {
        let _ = self.sender.send_to_addr(&[step], &self.address);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mixer(f32);
    impl Level for Mixer {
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

        // Same across headphone jack insertion or a different Bluetooth speaker.
        mixer.0 = 0.80;
        let _ = state.apply(&mut mixer, &bt, [KeyAction::Mute]).unwrap();
        let hp = AudioTarget::Headphone;
        mixer.0 = 0.0;
        let hp_up = state.apply(&mut mixer, &hp, [KeyAction::Up]).unwrap();
        assert_eq!(hp_up, Applied { mixer_step: 1, display_step: 1, muted: false });
    }
}
