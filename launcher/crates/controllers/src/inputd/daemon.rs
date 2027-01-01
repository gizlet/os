//! Linux runtime daemon for `gizlet-inputd` (`gizlet inputd serve`).
//!
//! - Installs runtime udev rule `/run/udev/rules.d/85-gizlet-inputd.rules` so
//!   unprivileged apps & containers see ONLY canonical `gizlet-vpad/*` nodes.
//! - Watches `/dev/input` with `inotify`, opens & `EVIOCGRAB`s physical gamepads
//!   (plus sibling Consumer Control `KEY_HOMEPAGE` and Brick Pro FN switches).
//! - Maintains canonical Xbox 360 virtual gamepads (`VirtualGamepad`) for active
//!   slots `0..4`, forwarding bidirectional `EV_FF` rumble to physical motors.
//! - Serves JSON-lines IPC on `/run/gizlet/inputd.sock` (`0600 root:root`).

use super::app_input::{AppInputConfig, ForegroundOverrideTracker};
use super::config::{ExtAction, InputdConfig};
use super::normalize::{
    classify_physical_group, detect_right_stick_layout, AbsAxis, CanonicalState, ExtEvent,
    PhysicalDeviceInfo, PhysicalDeviceState, RawPhysicalEvent, RightStickLayout, SlotRouter,
    ABS_BRAKE, ABS_GAS, ABS_HAT0X, ABS_HAT0Y, ABS_RX, ABS_RY, ABS_RZ, ABS_X, ABS_Y, ABS_Z,
    BTN_DPAD_RIGHT, BTN_DPAD_UP, BTN_SOUTH, BTN_THUMBR, BTN_TL2, BTN_TR2, BTN_TRIGGER_HAPPY1,
    BTN_TRIGGER_HAPPY2, BUS_BLUETOOTH, EV_ABS, EV_KEY, EV_SW, KEY_HOMEPAGE, SW_KEYPAD_SLIDE,
};
use super::uinput::{RumbleAction, VirtualGamepad};
use super::virtual_fn::{SelectHoldFilter, SelectPreSync};
use super::{InputdCommand, InputdEvent, InputdSnapshot, RUNTIME_UDEV_RULE_PATH, SOCKET_PATH};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const EV_SYN: u16 = 0x00;
const SYN_REPORT: u16 = 0x00;
const SYN_DROPPED: u16 = 0x03;
const EV_FF: u16 = 0x15;
const FF_RUMBLE: usize = 0x50;
const EV_CNT: usize = 0x20;
const FF_CNT: usize = 0x80;
const KEY_CNT: usize = 0x300;
const ABS_CNT: usize = 0x40;
const SW_CNT: usize = 0x20;
const KEY_A: usize = 30;
const MAX_IPC_CLIENTS: usize = 16;
const MAX_IPC_LINE_BYTES: usize = 64 * 1024;

const EVIOCGRAB: libc::c_ulong = (1 << 30) | (4 << 16) | ((b'E' as libc::c_ulong) << 8) | 0x90;
const EVIOCGID: libc::c_ulong = (2 << 30) | (8 << 16) | ((b'E' as libc::c_ulong) << 8) | 0x02;

const fn eviocg(nr: u64, size: usize) -> libc::c_ulong {
    ((2 << 30) | ((size as u64) << 16) | ((b'E' as u64) << 8) | nr) as libc::c_ulong
}

const fn eviocw(nr: u64, size: usize) -> libc::c_ulong {
    ((1 << 30) | ((size as u64) << 16) | ((b'E' as u64) << 8) | nr) as libc::c_ulong
}

fn bit(bits: &[u8], n: usize) -> bool {
    bits.get(n / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_shutdown_signals() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGTERM, handle_shutdown_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handle_shutdown_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

const RUNTIME_UDEV_RULE: &str = "\
# Installed at runtime by gizlet-inputd: expose canonical gizlet-vpad/* nodes to
# the input group. Physical gamepads actually managed by gizlet-inputd are
# grabbed and tightened to 0600 root:root directly by the daemon so unmanaged
# legacy joysticks (e.g. BTN_TRIGGER/BTN_BASE flightsticks) remain accessible.
SUBSYSTEM==\"input\", KERNEL==\"event*|js*\", ATTRS{phys}==\"gizlet-vpad/*\", MODE=\"0660\", OWNER=\"root\", GROUP=\"input\"
";

fn install_runtime_udev_rule() {
    let path = Path::new(RUNTIME_UDEV_RULE_PATH);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let needs_write = fs::read_to_string(path).ok().as_deref() != Some(RUNTIME_UDEV_RULE);
    if needs_write && fs::write(path, RUNTIME_UDEV_RULE).is_ok() {
        let _ = Command::new("udevadm")
            .args(["control", "--reload-rules"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn remove_runtime_udev_rule() {
    if fs::remove_file(RUNTIME_UDEV_RULE_PATH).is_ok() {
        let _ = Command::new("udevadm")
            .args(["control", "--reload-rules"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn input_group_gid() -> Option<libc::gid_t> {
    let name = CString::new("input").ok()?;
    let grp = unsafe { libc::getgrnam(name.as_ptr()) };
    if grp.is_null() { None } else { Some(unsafe { (*grp).gr_gid }) }
}

fn set_node_owner_mode(path: &Path, uid: libc::uid_t, gid: libc::gid_t, mode: u32) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.uid() != uid || meta.gid() != gid {
        if let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) {
            unsafe {
                libc::chown(c.as_ptr(), uid, gid);
            }
        }
    }
    if (meta.mode() & 0o7777) != mode {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
}

/// Finds the sibling `/dev/input/js*` device sharing the same sysfs input parent as `eventN`.
fn sibling_js_node(event_path: &Path) -> Option<PathBuf> {
    let ev_name = event_path.file_name()?.to_str()?;
    let device_dir = Path::new("/sys/class/input").join(ev_name).join("device");
    for entry in fs::read_dir(&device_dir).ok()?.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with("js") && s[2..].bytes().all(|b| b.is_ascii_digit()) {
            let p = Path::new("/dev/input").join(s.as_ref());
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

/// Extracts a stable USB parent bus-port token (e.g. `1-1.2`) from sysfs for grouping
/// multi-interface USB HID controllers.
fn sysfs_usb_parent(event_path: &Path) -> Option<String> {
    let ev_name = event_path.file_name()?.to_str()?;
    let canon = fs::canonicalize(Path::new("/sys/class/input").join(ev_name).join("device")).ok()?;
    for anc in canon.ancestors() {
        if anc.join("idVendor").is_file() && anc.join("idProduct").is_file() {
            return anc.file_name().map(|n| n.to_string_lossy().into_owned());
        }
    }
    None
}

/// Ensures every active `gizlet-vpad/*` node (`event*` and `js*`) is `0660 root:input`.
fn ensure_vpad_permissions(input_gid: Option<libc::gid_t>) {
    let Some(gid) = input_gid else { return };
    let Ok(entries) = fs::read_dir("/sys/class/input") else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if !s.starts_with("event") {
            continue;
        }
        let Ok(phys) = fs::read_to_string(entry.path().join("device/phys")) else { continue };
        if !super::is_vpad_phys(phys.trim()) {
            continue;
        }
        let ev_path = Path::new("/dev/input").join(s.as_ref());
        set_node_owner_mode(&ev_path, 0, gid, 0o660);
        if let Some(js) = sibling_js_node(&ev_path) {
            set_node_owner_mode(&js, 0, gid, 0o660);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeKind {
    /// Primary physical gamepad (grabbed with `EVIOCGRAB`, tightened to `0600 root:root`).
    Gamepad,
    /// Sibling Consumer Control node (`KEY_HOMEPAGE` on Bluetooth/USB gamepad) or Brick Pro FN switch.
    Sibling,
}

struct OpenPhysicalNode {
    path: PathBuf,
    js_path: Option<PathBuf>,
    file: File,
    group_id: String,
    kind: NodeKind,
    grabbed: bool,
    dropping: bool,
    has_rumble: bool,
    ff_effect_id: Option<i16>,
}

impl OpenPhysicalNode {
    fn play_rumble(&mut self, strong: u16, weak: u16, duration_ms: u16) {
        if !self.has_rumble {
            return;
        }
        let raw = self.file.as_raw_fd();
        let mut eff: libc::ff_effect = unsafe { std::mem::zeroed() };
        eff.type_ = FF_RUMBLE as u16;
        eff.id = self.ff_effect_id.unwrap_or(-1);
        eff.replay.length = duration_ms;
        unsafe {
            std::ptr::write(
                eff.u.as_mut_ptr().cast::<libc::ff_rumble_effect>(),
                libc::ff_rumble_effect { strong_magnitude: strong, weak_magnitude: weak },
            );
        }
        let eviocsff = eviocw(0x80, std::mem::size_of::<libc::ff_effect>());
        let mut rc = unsafe { libc::ioctl(raw, eviocsff as _, &mut eff) };
        if rc < 0 && self.ff_effect_id.is_some() {
            self.stop_rumble();
            eff.id = -1;
            rc = unsafe { libc::ioctl(raw, eviocsff as _, &mut eff) };
        }
        if rc < 0 {
            return;
        }
        self.ff_effect_id = Some(eff.id);
        let mut play: libc::input_event = unsafe { std::mem::zeroed() };
        play.type_ = EV_FF;
        play.code = eff.id as u16;
        play.value = 1;
        unsafe {
            libc::write(raw, (&raw const play).cast(), std::mem::size_of_val(&play));
        }
    }

    fn stop_rumble(&mut self) {
        if let Some(id) = self.ff_effect_id.take() {
            let raw = self.file.as_raw_fd();
            let mut stop: libc::input_event = unsafe { std::mem::zeroed() };
            stop.type_ = EV_FF;
            stop.code = id as u16;
            stop.value = 0;
            let eviocrmff = eviocw(0x81, std::mem::size_of::<libc::c_int>());
            unsafe {
                libc::write(raw, (&raw const stop).cast(), std::mem::size_of_val(&stop));
                libc::ioctl(raw, eviocrmff as _, id as libc::c_ulong);
            }
        }
    }

    fn release_and_restore(&mut self, input_gid: Option<libc::gid_t>) {
        self.stop_rumble();
        if self.grabbed {
            unsafe {
                libc::ioctl(self.file.as_raw_fd(), EVIOCGRAB as _, 0 as libc::c_int);
            }
            self.grabbed = false;
        }
        if self.kind == NodeKind::Gamepad {
            if let Some(gid) = input_gid {
                set_node_owner_mode(&self.path, 0, gid, 0o660);
                if let Some(ref js) = self.js_path {
                    set_node_owner_mode(js, 0, gid, 0o660);
                }
            }
        }
    }
}

struct IpcClient {
    id: u64,
    stream: UnixStream,
    buf: Vec<u8>,
    subscribed_state: bool,
    subscribe_raw: bool,
}

impl IpcClient {
    fn send_event(&mut self, ev: &InputdEvent) -> bool {
        let Ok(line) = serde_json::to_string(ev) else {
            return true;
        };
        let mut payload = line.into_bytes();
        payload.push(b'\n');
        self.stream.write_all(&payload).is_ok()
    }
}

fn read_ioctl_string(fd: libc::c_int, nr: u64) -> String {
    let mut buf = [0u8; 256];
    if unsafe { libc::ioctl(fd, eviocg(nr, buf.len() - 1) as _, buf.as_mut_ptr()) } < 0 {
        return String::new();
    }
    CStr::from_bytes_until_nul(&buf)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn is_volume_device(path: &Path, name: &str) -> bool {
    if matches!(name, "gpio-keys-vol" | "gpio-keys-volume" | "adc-keys") {
        return true;
    }
    if let (Ok(vol), Ok(this)) = (fs::canonicalize("/dev/input/gizlet-volume-keys"), fs::canonicalize(path)) {
        if vol == this {
            return true;
        }
    }
    false
}

struct ProbedNode {
    file: File,
    info: PhysicalDeviceInfo,
    abs: BTreeMap<u16, AbsAxis>,
    kind: NodeKind,
    initial_keys: Vec<u16>,
    initial_fn_switch: Option<bool>,
}

fn probe_evdev_node(path: &Path, existing_groups: &HashSet<String>) -> Option<ProbedNode> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .or_else(|_| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(path)
        })
        .ok()?;
    let fd = file.as_raw_fd();
    if super::is_vpad_fd(fd) || gizlet_device::virtual_input::is_broker_device_fd(fd) {
        return None;
    }
    let name = read_ioctl_string(fd, 0x06);
    let phys = read_ioctl_string(fd, 0x07);
    let uniq = read_ioctl_string(fd, 0x08);
    if phys.starts_with("gizlet-bt-remote/") || is_volume_device(path, &name) {
        return None;
    }

    let mut id_raw = [0u16; 4];
    if unsafe { libc::ioctl(fd, EVIOCGID as _, id_raw.as_mut_ptr()) } < 0 {
        return None;
    }
    let (bustype, vendor, product, version) = (id_raw[0], id_raw[1], id_raw[2], id_raw[3]);

    let mut ev_bits = [0u8; EV_CNT / 8];
    if unsafe { libc::ioctl(fd, eviocg(0x20, ev_bits.len()) as _, ev_bits.as_mut_ptr()) } < 0 {
        return None;
    }
    let mut key_bits = [0u8; KEY_CNT / 8];
    if bit(&ev_bits, EV_KEY as usize) {
        unsafe { libc::ioctl(fd, eviocg(0x20 + EV_KEY as u64, key_bits.len()) as _, key_bits.as_mut_ptr()) };
    }
    let mut abs_bits = [0u8; ABS_CNT / 8];
    if bit(&ev_bits, EV_ABS as usize) {
        unsafe { libc::ioctl(fd, eviocg(0x20 + EV_ABS as u64, abs_bits.len()) as _, abs_bits.as_mut_ptr()) };
    }
    let mut sw_bits = [0u8; SW_CNT / 8];
    if bit(&ev_bits, EV_SW as usize) {
        unsafe { libc::ioctl(fd, eviocg(0x20 + EV_SW as u64, sw_bits.len()) as _, sw_bits.as_mut_ptr()) };
    }

    let has_gamepad_btn = (BTN_SOUTH..=BTN_THUMBR).any(|b| bit(&key_bits, b as usize))
        || (BTN_DPAD_UP..=BTN_DPAD_RIGHT).any(|b| bit(&key_bits, b as usize));
    let has_keyboard_alpha = bit(&key_bits, KEY_A);
    let has_homepage = bit(&key_bits, KEY_HOMEPAGE as usize);
    let has_fn_switch = bit(&sw_bits, SW_KEYPAD_SLIDE as usize) && name.contains("FN Switch");

    let usb_parent = sysfs_usb_parent(path);
    let (group_id, transport) =
        classify_physical_group(bustype, vendor, product, &name, &uniq, usb_parent.as_deref());

    let kind = if has_gamepad_btn && !has_keyboard_alpha {
        NodeKind::Gamepad
    } else if has_fn_switch {
        NodeKind::Sibling
    } else if has_homepage
        && !has_keyboard_alpha
        && (existing_groups.contains(&group_id)
            || (bustype == BUS_BLUETOOTH && !uniq.trim().is_empty() && name.to_ascii_lowercase().contains("consumer")))
    {
        NodeKind::Sibling
    } else {
        return None;
    };

    let mut abs = BTreeMap::new();
    for code in [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_GAS, ABS_BRAKE, ABS_HAT0X, ABS_HAT0Y] {
        if !bit(&abs_bits, code as usize) {
            continue;
        }
        let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(fd, eviocg(0x40 + code as u64, std::mem::size_of::<libc::input_absinfo>()) as _, &mut info) } == 0 {
            abs.insert(
                code,
                AbsAxis { value: info.value, min: info.minimum, max: info.maximum, flat: info.flat },
            );
        }
    }

    let mut has_rumble = false;
    if bit(&ev_bits, EV_FF as usize) {
        let mut ff_bits = [0u8; FF_CNT / 8];
        if unsafe { libc::ioctl(fd, eviocg(0x20 + EV_FF as u64, ff_bits.len()) as _, ff_bits.as_mut_ptr()) } >= 0 {
            has_rumble = bit(&ff_bits, FF_RUMBLE);
        }
    }

    let mut initial_keys = Vec::new();
    if bit(&ev_bits, EV_KEY as usize) {
        let mut key_state = [0u8; KEY_CNT / 8];
        if unsafe { libc::ioctl(fd, eviocg(0x18, key_state.len()) as _, key_state.as_mut_ptr()) } >= 0 {
            for code in 0..KEY_CNT {
                if bit(&key_state, code) {
                    initial_keys.push(code as u16);
                }
            }
        }
    }

    let initial_fn_switch = if has_fn_switch {
        let mut sw_state = [0u8; SW_CNT / 8];
        if unsafe { libc::ioctl(fd, eviocg(0x1b, sw_state.len()) as _, sw_state.as_mut_ptr()) } >= 0 {
            Some(bit(&sw_state, SW_KEYPAD_SLIDE as usize))
        } else {
            None
        }
    } else {
        None
    };

    let has_sticks = abs.contains_key(&ABS_X) && abs.contains_key(&ABS_Y);
    let has_digital_triggers = bit(&key_bits, BTN_TL2 as usize) || bit(&key_bits, BTN_TR2 as usize);
    let has_right_stick = (abs.contains_key(&ABS_RX) && abs.contains_key(&ABS_RY))
        || detect_right_stick_layout(&abs, has_digital_triggers) != RightStickLayout::Standard;
    let has_dpad = (BTN_DPAD_UP..=BTN_DPAD_RIGHT).any(|b| bit(&key_bits, b as usize))
        || (abs.contains_key(&ABS_HAT0X) && abs.contains_key(&ABS_HAT0Y));

    let info = PhysicalDeviceInfo {
        id: group_id,
        name: if name.is_empty() { format!("{vendor:04x}:{product:04x}") } else { name },
        transport,
        bustype,
        vendor,
        product,
        version,
        has_sticks,
        has_right_stick,
        has_dpad,
        has_rumble,
        has_f1: bit(&key_bits, BTN_TRIGGER_HAPPY1 as usize),
        has_f2: bit(&key_bits, BTN_TRIGGER_HAPPY2 as usize),
        has_fn_switch,
        connected: true,
    };

    Some(ProbedNode { file, info, abs, kind, initial_keys, initial_fn_switch })
}

struct Daemon {
    prefix: PathBuf,
    device_dir: PathBuf,
    cfg: InputdConfig,
    app_input: AppInputConfig,
    overrides: ForegroundOverrideTracker,
    input_gid: Option<libc::gid_t>,
    nodes: HashMap<PathBuf, OpenPhysicalNode>,
    router: SlotRouter,
    virtual_fn: SelectHoldFilter,
    vpads: BTreeMap<u8, VirtualGamepad>,
    clients: Vec<IpcClient>,
    next_client_id: u64,
    screen_off: bool,
}

impl Daemon {
    fn new(prefix: PathBuf, device_dir: PathBuf) -> Self {
        let cfg = InputdConfig::load(&InputdConfig::config_path(&device_dir));
        let app_input = AppInputConfig::profile_dir_for_prefix(&prefix)
            .map(|dir| AppInputConfig::load_or_migrate(&dir, cfg.dpad_as_left_stick))
            .unwrap_or_default();
        Self {
            prefix,
            device_dir,
            cfg,
            app_input,
            overrides: ForegroundOverrideTracker::default(),
            input_gid: input_group_gid(),
            nodes: HashMap::new(),
            router: SlotRouter::default(),
            virtual_fn: SelectHoldFilter::default(),
            vpads: BTreeMap::new(),
            clients: Vec::new(),
            next_client_id: 1,
            screen_off: false,
        }
    }

    fn save_app_input(&self) {
        if let Some(dir) = AppInputConfig::profile_dir_for_prefix(&self.prefix) {
            let _ = self.app_input.save(&dir);
        }
    }

    /// Mirrors `app_input.default.is_ab_swapped()` into the profile's `settings.ini`
    /// so external readers (e.g. `host_broker`, desktop tools, or downgrades) stay aligned.
    fn mirror_profile_swap_ab_to_settings(&self) {
        let Some(dir) = AppInputConfig::profile_dir_for_prefix(&self.prefix) else {
            return;
        };
        let path = gizlet_base::settings::settings_path(&dir);
        let mut settings = gizlet_base::settings::Settings::load(&path);
        let swapped = self.app_input.default.is_ab_swapped();
        if settings.swap_ab != swapped {
            settings.swap_ab = swapped;
            let _ = settings.save(&path);
        }
    }

    fn is_virtual_fn_bypassed(&self) -> bool {
        self.screen_off || self.clients.iter().any(|c| c.subscribe_raw)
    }

    /// Retries `EVIOCGRAB` for physical gamepad nodes whose initial grab failed
    /// (for instance, while `gizlet-power` temporarily held the grab around wake).
    fn retry_ungrabbed_nodes(&mut self) -> bool {
        let mut regained = false;
        for node in self.nodes.values_mut() {
            if node.kind != NodeKind::Gamepad || node.grabbed {
                continue;
            }
            if unsafe { libc::ioctl(node.file.as_raw_fd(), EVIOCGRAB as _, 1 as libc::c_int) } == 0 {
                node.grabbed = true;
                regained = true;
            }
        }
        regained
    }

    fn resync_all_from_kernel(&mut self) {
        let group_ids: Vec<String> = self
            .nodes
            .values()
            .map(|n| n.group_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        for group_id in group_ids {
            self.resync_group_from_kernel(&group_id);
        }
        self.reconcile_vpads();
    }

    fn ensure_managed_permissions(&self) {
        ensure_vpad_permissions(self.input_gid);
        for node in self.nodes.values() {
            if node.kind == NodeKind::Gamepad {
                set_node_owner_mode(&node.path, 0, 0, 0o600);
                if let Some(ref js) = node.js_path {
                    set_node_owner_mode(js, 0, 0, 0o600);
                }
            }
        }
    }

    fn snapshot(&self) -> InputdSnapshot {
        InputdSnapshot {
            config: self.cfg.clone(),
            devices: self.router.device_infos(),
            builtin_stickless: self.router.builtin_is_stickless(),
            has_extra_controls: self.router.has_extra_controls(),
            fn_switch_state: self.router.fn_switch_state(),
            active_slots: self.vpads.keys().copied().collect(),
            app_input: self.app_input.clone(),
            foreground_app: self.overrides.active_foreground().map(str::to_string),
            suspend_mode: self.overrides.suspend_mode(),
        }
    }

    fn broadcast_state(&mut self) {
        let ev = InputdEvent::State(self.snapshot());
        let mut dropped = Vec::new();
        self.clients.retain_mut(|c| {
            if !c.subscribed_state {
                return true;
            }
            let ok = c.send_event(&ev);
            if !ok {
                dropped.push(c.id);
            }
            ok
        });
        let mut leases_changed = false;
        for id in dropped {
            leases_changed |= self.overrides.on_client_disconnected(id);
        }
        if leases_changed {
            self.reconcile_vpads();
        }
    }

    fn broadcast_raw(&mut self, device_id: &str, code: &str, pressed: bool) {
        if !self.clients.iter().any(|c| c.subscribe_raw) {
            return;
        }
        let ev = InputdEvent::Raw(RawPhysicalEvent {
            device_id: device_id.to_string(),
            code: code.to_string(),
            pressed,
        });
        self.clients.retain_mut(|c| !c.subscribe_raw || c.send_event(&ev));
    }

    fn scan_input_dir(&mut self) -> bool {
        let Ok(entries) = fs::read_dir("/dev/input") else {
            return false;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("event")))
            .collect();
        paths.sort();

        let present: HashSet<PathBuf> = paths.iter().cloned().collect();
        let mut changed = false;

        // Remove vanished nodes cleanly.
        let gone: Vec<PathBuf> = self.nodes.keys().filter(|p| !present.contains(*p)).cloned().collect();
        for p in gone {
            self.remove_node(&p);
            changed = true;
        }

        // Two passes: primary Gamepad nodes first so Sibling Consumer Control nodes
        // immediately find their parent group_id in `existing_groups`.
        for pass in 0..2 {
            let existing_groups: HashSet<String> = self.nodes.values().map(|n| n.group_id.clone()).collect();
            for path in &paths {
                if self.nodes.contains_key(path) {
                    continue;
                }
                let Some(probed) = probe_evdev_node(path, &existing_groups) else {
                    continue;
                };
                if pass == 0 && probed.kind != NodeKind::Gamepad {
                    continue;
                }
                if pass == 1 && probed.kind != NodeKind::Sibling {
                    continue;
                }
                let group_id = probed.info.id.clone();
                let mut grabbed = false;
                let js_path = if probed.kind == NodeKind::Gamepad {
                    if unsafe { libc::ioctl(probed.file.as_raw_fd(), EVIOCGRAB as _, 1 as libc::c_int) } == 0 {
                        grabbed = true;
                    }
                    set_node_owner_mode(path, 0, 0, 0o600);
                    let js = sibling_js_node(path);
                    if let Some(ref j) = js {
                        set_node_owner_mode(j, 0, 0, 0o600);
                    }
                    js
                } else {
                    None
                };

                // Merge into existing logical device or insert new one.
                if let Some(dev) = self.router.device_mut(&group_id) {
                    if probed.kind == NodeKind::Gamepad {
                        dev.info.name = probed.info.name;
                        dev.info.has_sticks |= probed.info.has_sticks;
                        dev.info.has_right_stick |= probed.info.has_right_stick;
                        dev.info.has_dpad |= probed.info.has_dpad;
                        dev.info.has_rumble |= probed.info.has_rumble;
                    }
                    dev.info.has_f1 |= probed.info.has_f1;
                    dev.info.has_f2 |= probed.info.has_f2;
                    dev.info.has_fn_switch |= probed.info.has_fn_switch;
                    for (code, ax) in probed.abs {
                        dev.abs.entry(code).or_insert(ax);
                    }
                    dev.refresh_layout();
                    let had_select = dev.select_held();
                    dev.seed_keys(&probed.initial_keys);
                    if !had_select && dev.select_held() {
                        self.virtual_fn.seed_state(&group_id, true);
                    }
                    if let Some(sw) = probed.initial_fn_switch {
                        dev.seed_fn_switch(sw);
                    }
                } else if probed.kind == NodeKind::Gamepad {
                    let mut dev = PhysicalDeviceState::new(probed.info.clone(), probed.abs);
                    dev.seed_keys(&probed.initial_keys);
                    if dev.select_held() {
                        self.virtual_fn.seed_state(&group_id, true);
                    }
                    if let Some(sw) = probed.initial_fn_switch {
                        dev.seed_fn_switch(sw);
                    }
                    self.router.upsert_device(dev);
                } else {
                    // Sibling without an open primary gamepad yet — skip for now.
                    continue;
                }

                self.nodes.insert(
                    path.clone(),
                    OpenPhysicalNode {
                        path: path.clone(),
                        js_path,
                        file: probed.file,
                        group_id,
                        kind: probed.kind,
                        grabbed,
                        dropping: false,
                        has_rumble: probed.info.has_rumble,
                        ff_effect_id: None,
                    },
                );
                changed = true;
            }
        }

        if changed {
            self.reconcile_vpads();
            self.broadcast_state();
        }
        changed
    }

    fn remove_node(&mut self, path: &Path) {
        let Some(mut node) = self.nodes.remove(path) else {
            return;
        };
        node.stop_rumble();
        let group_id = node.group_id.clone();
        let still_has_primary = self
            .nodes
            .values()
            .any(|n| n.group_id == group_id && n.kind == NodeKind::Gamepad);
        if !still_has_primary {
            self.router.remove_device(&group_id);
            self.virtual_fn.remove_device(&group_id);
        }
    }

    fn reconcile_vpads(&mut self) {
        let bypass = self.is_virtual_fn_bypassed();
        let active_profile = self.overrides.effective_profile(&self.app_input);
        let (desired, pre_sync) = self.router.compute_slots_filtered_with_profile(
            &self.cfg,
            active_profile.as_ref(),
            &mut self.virtual_fn,
            bypass,
            Instant::now(),
        );
        let desired_slots: HashSet<u8> = desired.keys().copied().collect();
        self.vpads.retain(|slot, _| desired_slots.contains(slot));

        let mut created_any = false;
        for (&slot, state) in &desired {
            let mut created_this = false;
            if !self.vpads.contains_key(&slot) {
                match VirtualGamepad::create(slot) {
                    Ok(vpad) => {
                        self.vpads.insert(slot, vpad);
                        created_any = true;
                        created_this = true;
                    }
                    Err(e) => {
                        eprintln!("gizlet-inputd: failed creating virtual gamepad slot {slot}: {e}");
                        continue;
                    }
                }
            }
            if let Some(vpad) = self.vpads.get_mut(&slot) {
                if slot == 0 && !created_this && pre_sync != SelectPreSync::None {
                    let select_pulse = {
                        let raw = CanonicalState { select: true, ..CanonicalState::default() };
                        match active_profile.as_ref() {
                            Some(prof) => raw.apply_app_profile(prof),
                            None => raw,
                        }
                    };
                    match pre_sync {
                        SelectPreSync::PressSelectFirst => {
                            let mut pre = vpad.last_state();
                            pre.merge(&select_pulse);
                            let _ = vpad.sync_state(&pre);
                        }
                        SelectPreSync::TapSelectFirst => {
                            let base = vpad.last_state();
                            let mut pre = base;
                            pre.merge(&select_pulse);
                            let _ = vpad.sync_state(&pre);
                            let _ = vpad.sync_state(&base);
                        }
                        SelectPreSync::ReleaseSelectFirst => {
                            let mut pre = vpad.last_state();
                            if select_pulse.select { pre.select = false; }
                            if select_pulse.south { pre.south = false; }
                            if select_pulse.east { pre.east = false; }
                            if select_pulse.north { pre.north = false; }
                            if select_pulse.west { pre.west = false; }
                            if select_pulse.l1 { pre.l1 = false; }
                            if select_pulse.r1 { pre.r1 = false; }
                            if select_pulse.start { pre.start = false; }
                            if select_pulse.l3 { pre.l3 = false; }
                            if select_pulse.r3 { pre.r3 = false; }
                            if select_pulse.lt > 0 { pre.lt = 0; }
                            if select_pulse.rt > 0 { pre.rt = 0; }
                            let _ = vpad.sync_state(&pre);
                        }
                        SelectPreSync::None => {}
                    }
                }
                let _ = vpad.sync_state(state);
            }
        }
        if created_any {
            ensure_vpad_permissions(self.input_gid);
        }
    }

    fn resync_group_from_kernel(&mut self, group_id: &str) {
        let node_fds: Vec<libc::c_int> = self
            .nodes
            .values()
            .filter(|n| n.group_id == group_id)
            .map(|n| n.file.as_raw_fd())
            .collect();
        let Some(dev) = self.router.device_mut(group_id) else {
            return;
        };
        dev.reset_buttons();
        let tracked_axes: Vec<u16> = dev.abs.keys().copied().collect();
        for fd in node_fds {
            let mut ev_bits = [0u8; EV_CNT / 8];
            if unsafe { libc::ioctl(fd, eviocg(0x20, ev_bits.len()) as _, ev_bits.as_mut_ptr()) } < 0 {
                continue;
            }
            if bit(&ev_bits, EV_KEY as usize) {
                let mut key_state = [0u8; KEY_CNT / 8];
                if unsafe { libc::ioctl(fd, eviocg(0x18, key_state.len()) as _, key_state.as_mut_ptr()) } >= 0 {
                    let mut held = Vec::new();
                    for code in 0..KEY_CNT {
                        if bit(&key_state, code) {
                            held.push(code as u16);
                        }
                    }
                    dev.seed_keys(&held);
                }
            }
            if bit(&ev_bits, EV_ABS as usize) {
                let mut abs_bits = [0u8; ABS_CNT / 8];
                if unsafe { libc::ioctl(fd, eviocg(0x20 + EV_ABS as u64, abs_bits.len()) as _, abs_bits.as_mut_ptr()) } >= 0 {
                    for &code in &tracked_axes {
                        if !bit(&abs_bits, code as usize) {
                            continue;
                        }
                        let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
                        if unsafe {
                            libc::ioctl(
                                fd,
                                eviocg(0x40 + code as u64, std::mem::size_of::<libc::input_absinfo>()) as _,
                                &mut info,
                            )
                        } == 0
                        {
                            dev.resync_abs(code, info.value);
                        }
                    }
                }
            }
            if dev.info.has_fn_switch && bit(&ev_bits, EV_SW as usize) {
                let mut sw_bits = [0u8; SW_CNT / 8];
                if unsafe { libc::ioctl(fd, eviocg(0x20 + EV_SW as u64, sw_bits.len()) as _, sw_bits.as_mut_ptr()) } >= 0
                    && bit(&sw_bits, SW_KEYPAD_SLIDE as usize)
                {
                    let mut sw_state = [0u8; SW_CNT / 8];
                    if unsafe { libc::ioctl(fd, eviocg(0x1b, sw_state.len()) as _, sw_state.as_mut_ptr()) } >= 0 {
                        dev.seed_fn_switch(bit(&sw_state, SW_KEYPAD_SLIDE as usize));
                    }
                }
            }
        }
        let select_held = dev.select_held();
        self.virtual_fn.seed_state(group_id, select_held);
    }

    fn handle_physical_readable(&mut self, path: &Path) {
        let Some((fd, group_id, mut dropping)) = self
            .nodes
            .get(path)
            .map(|n| (n.file.as_raw_fd(), n.group_id.clone(), n.dropping))
        else {
            return;
        };
        let mut buf: [libc::input_event; 64] = unsafe { std::mem::zeroed() };
        let mut disconnected = false;
        let mut dirty = false;
        let mut ext_events: Vec<ExtEvent> = Vec::new();
        let mut raw_events: Vec<(&'static str, bool)> = Vec::new();

        loop {
            let n = unsafe {
                libc::read(
                    fd,
                    buf.as_mut_ptr().cast(),
                    std::mem::size_of_val(&buf),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.raw_os_error() != Some(libc::EAGAIN) {
                    disconnected = true;
                }
                break;
            }
            if n == 0 {
                disconnected = true;
                break;
            }
            let count = n as usize / std::mem::size_of::<libc::input_event>();
            for ev in &buf[..count] {
                if ev.type_ == EV_SYN && ev.code == SYN_DROPPED {
                    dropping = true;
                    dirty = false;
                    continue;
                }
                if ev.type_ == EV_SYN && ev.code == SYN_REPORT {
                    if dropping {
                        dropping = false;
                        self.resync_group_from_kernel(&group_id);
                        self.reconcile_vpads();
                        dirty = false;
                    } else if dirty {
                        self.reconcile_vpads();
                        dirty = false;
                    }
                    continue;
                }
                if dropping {
                    continue;
                }
                if let Some(dev) = self.router.device_mut(&group_id) {
                    let (ext, raw_name) = dev.apply_event(ev.type_, ev.code, ev.value);
                    dirty = true;
                    if let Some(e) = ext {
                        ext_events.push(e);
                    }
                    if let Some(name) = raw_name {
                        raw_events.push((name, ev.value != 0));
                    }
                }
            }
            if count < buf.len() {
                break;
            }
        }

        if disconnected {
            self.remove_node(path);
            self.reconcile_vpads();
            self.broadcast_state();
            return;
        }

        // If SYN_DROPPED arrived at the tail of a burst with no trailing SYN_REPORT,
        // resynchronize immediately so a lost button release never stays stuck.
        if dropping {
            dropping = false;
            self.resync_group_from_kernel(&group_id);
            self.reconcile_vpads();
        } else if dirty {
            self.reconcile_vpads();
        }

        if let Some(node) = self.nodes.get_mut(path) {
            node.dropping = dropping;
        }

        for (code, pressed) in raw_events {
            self.broadcast_raw(&group_id, code, pressed);
        }
        for ext in ext_events {
            self.dispatch_ext_event(ext);
        }
    }

    fn dispatch_ext_event(&mut self, ev: ExtEvent) {
        if self.screen_off {
            return;
        }
        let action = match ev {
            ExtEvent::F1Pressed => self.cfg.extra_bindings.f1,
            ExtEvent::F2Pressed => self.cfg.extra_bindings.f2,
            ExtEvent::FnSwitchChanged(true) => self.cfg.extra_bindings.fn_switch_on,
            ExtEvent::FnSwitchChanged(false) => self.cfg.extra_bindings.fn_switch_off,
        };
        match action {
            ExtAction::None => {}
            ExtAction::MuteToggle => {
                crate::bt_remote::daemon::send_volume_cmd(b'M');
            }
            ExtAction::DpadStickToggle => {
                if let Some(app_id) = self.overrides.active_foreground().map(str::to_string) {
                    let mut prof = self.app_input.effective(Some(&app_id));
                    prof.dpad_as_left_stick = Some(!prof.effective_dpad_stick());
                    self.app_input.set_app_profile(&app_id, prof);
                } else {
                    let mut def = self.app_input.default.clone();
                    def.dpad_as_left_stick = Some(!def.effective_dpad_stick());
                    self.app_input.set_default_profile(def);
                }
                self.save_app_input();
                self.reconcile_vpads();
                self.broadcast_state();
            }
            ExtAction::PerfCycle => {
                cycle_cpu_governor();
            }
            ExtAction::BrightnessStep => {
                step_brightness(&self.device_dir);
            }
            ExtAction::QuickMenu => {
                if let Some(vpad) = self.vpads.get_mut(&0) {
                    let _ = vpad.pulse_mode();
                }
            }
        }
    }

    fn handle_vpad_ff(&mut self, slot: u8) {
        let actions = match self.vpads.get_mut(&slot) {
            Some(vpad) => vpad.drain_ff(),
            None => return,
        };
        if actions.is_empty() {
            return;
        }
        let target_ids: HashSet<String> = self
            .router
            .devices_in_slot(slot, &self.cfg)
            .into_iter()
            .collect();
        for action in actions {
            for node in self.nodes.values_mut() {
                if !node.has_rumble || !target_ids.contains(&node.group_id) {
                    continue;
                }
                match action {
                    RumbleAction::Play { strong, weak, duration_ms } if self.cfg.rumble_enabled => {
                        node.play_rumble(strong, weak, duration_ms);
                    }
                    RumbleAction::Play { .. } | RumbleAction::Stop => {
                        node.stop_rumble();
                    }
                }
            }
        }
    }

    fn handle_ipc_command(&mut self, client_id: u64, cmd: InputdCommand) {
        let path = InputdConfig::config_path(&self.device_dir);
        match cmd {
            InputdCommand::GetState => {
                let ev = InputdEvent::State(self.snapshot());
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
                    c.subscribed_state = true;
                    let _ = c.send_event(&ev);
                }
            }
            InputdCommand::Reload => {
                self.cfg = InputdConfig::load(&path);
                if let Some(dir) = AppInputConfig::profile_dir_for_prefix(&self.prefix) {
                    self.app_input = AppInputConfig::load_or_migrate(&dir, self.cfg.dpad_as_left_stick);
                }
                self.reconcile_vpads();
                self.broadcast_state();
            }
            InputdCommand::UpdateDevice { profile } => {
                self.cfg.upsert_profile(profile);
                let _ = self.cfg.save(&path);
                self.reconcile_vpads();
                self.broadcast_state();
            }
            InputdCommand::ResetDevice { id } => {
                self.cfg.reset_profile(&id);
                let _ = self.cfg.save(&path);
                self.reconcile_vpads();
                self.broadcast_state();
            }
            InputdCommand::SetDpadAsLeftStick { enabled } => {
                let mut def = self.app_input.default.clone();
                def.dpad_as_left_stick = if enabled { Some(true) } else { None };
                self.app_input.set_default_profile(def);
                self.save_app_input();
                if self.cfg.dpad_as_left_stick != enabled {
                    self.cfg.dpad_as_left_stick = enabled;
                    let _ = self.cfg.save(&path);
                }
                self.reconcile_vpads();
                self.broadcast_state();
            }
            InputdCommand::SetRumbleEnabled { enabled } => {
                self.cfg.rumble_enabled = enabled;
                if !enabled {
                    for node in self.nodes.values_mut() {
                        node.stop_rumble();
                    }
                }
                let _ = self.cfg.save(&path);
                self.broadcast_state();
            }
            InputdCommand::SetExtraBindings { bindings } => {
                self.cfg.extra_bindings = bindings;
                let _ = self.cfg.save(&path);
                self.broadcast_state();
            }
            InputdCommand::SubscribeRaw { active } => {
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
                    c.subscribe_raw = active;
                }
                self.reconcile_vpads();
            }
            InputdCommand::InjectRemote { state } => {
                self.router.set_remote_state(state.map(|s| s.into_canonical()));
                self.reconcile_vpads();
            }
            InputdCommand::SetProfileDefaultInput { profile } => {
                self.app_input.set_default_profile(profile);
                self.save_app_input();
                self.mirror_profile_swap_ab_to_settings();
                self.reconcile_vpads();
                self.broadcast_state();
            }
            InputdCommand::SetAppInputProfile { app_id, profile } => {
                self.app_input.set_app_profile(&app_id, profile);
                self.save_app_input();
                self.reconcile_vpads();
                self.broadcast_state();
            }
            InputdCommand::ResetAppInputProfile { app_id } => {
                self.app_input.reset_app_profile(&app_id);
                self.save_app_input();
                self.reconcile_vpads();
                self.broadcast_state();
            }
            InputdCommand::SetForegroundApp { app_id } => {
                if self.overrides.set_foreground(client_id, app_id) {
                    self.reconcile_vpads();
                    self.broadcast_state();
                }
            }
            InputdCommand::SetSuspendAppOverride { mode } => {
                let changed = self.overrides.set_suspend(client_id, mode);
                self.reconcile_vpads();
                let ev = InputdEvent::State(self.snapshot());
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == client_id) {
                    let _ = c.send_event(&ev);
                }
                if changed {
                    self.broadcast_state();
                }
            }
        }
    }

    fn shutdown(&mut self) {
        self.vpads.clear();
        let gid = self.input_gid;
        for node in self.nodes.values_mut() {
            node.release_and_restore(gid);
        }
        self.nodes.clear();
        remove_runtime_udev_rule();
        let _ = fs::remove_file(SOCKET_PATH);
    }
}

fn step_brightness(device_dir: &Path) {
    let Ok(mut bl) = gizlet_device::backlight::Backlight::detect() else {
        return;
    };
    if bl.is_blanked() {
        return;
    }
    let cur = bl.percent().unwrap_or(60);
    let next = if cur >= 95 { 20 } else { (cur + 20).min(100) };
    if let Ok(actual) = bl.set_toward(f32::from(next) / 100.0, if next > cur { 1 } else { -1 }) {
        let actual_pct = gizlet_device::device_levels::quantize_brightness(actual);
        let prefix = device_dir.parent().unwrap_or(device_dir);
        let _ = gizlet_base::write_atomic(
            &gizlet_device::device_levels::brightness_path(prefix),
            &gizlet_device::device_levels::format_brightness(actual_pct),
        );
        gizlet_device::device_levels::mark_restored(&gizlet_device::device_levels::brightness_stamp_path(prefix));
    }
}

/// Cycles runtime CPU cpufreq governors cleanly (e.g. `powersave` -> `schedutil`/`ondemand` -> `performance`)
/// across all CPU policies without touching FAT16 boot configuration.
fn cycle_cpu_governor() {
    let Ok(entries) = fs::read_dir("/sys/devices/system/cpu/cpufreq") else {
        return;
    };
    let mut policies: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("policy")))
        .collect();
    policies.sort();
    let Some(first) = policies.first() else {
        return;
    };
    let Ok(avail_raw) = fs::read_to_string(first.join("scaling_available_governors")) else {
        return;
    };
    let avail: Vec<&str> = avail_raw.split_whitespace().collect();
    let preferred = ["powersave", "schedutil", "ondemand", "performance"];
    let cycle: Vec<&str> = preferred.into_iter().filter(|g| avail.contains(g)).collect();
    if cycle.len() < 2 {
        return;
    }
    let cur = fs::read_to_string(first.join("scaling_governor"))
        .unwrap_or_default()
        .trim()
        .to_string();
    let cur_idx = cycle.iter().position(|&g| g == cur).unwrap_or(0);
    let next = cycle[(cur_idx + 1) % cycle.len()];
    for policy in &policies {
        let _ = fs::write(policy.join("scaling_governor"), format!("{next}\n"));
    }
}

fn create_inotify_input_watch() -> Option<libc::c_int> {
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let dir = CString::new("/dev/input").ok()?;
    let mask = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_TO
        | libc::IN_MOVED_FROM
        | libc::IN_ATTRIB
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;
    if unsafe { libc::inotify_add_watch(fd, dir.as_ptr(), mask) } < 0 {
        unsafe { libc::close(fd) };
        return None;
    }
    Some(fd)
}

/// Entry point for `gizlet inputd serve`.
pub fn run(prefix: PathBuf, device_dir: PathBuf) -> io::Result<()> {
    install_shutdown_signals();
    install_runtime_udev_rule();

    let sock_path = Path::new(SOCKET_PATH);
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = fs::remove_file(sock_path);
    let old_umask = unsafe { libc::umask(0o177) };
    let bind_res = UnixListener::bind(sock_path);
    unsafe { libc::umask(old_umask) };
    let listener = bind_res?;
    listener.set_nonblocking(true)?;
    fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600))?;

    let mut inotify_fd = create_inotify_input_watch();
    let mut screen_watch = gizlet_device::awake::ScreenWatch::connect_default();
    let mut daemon = Daemon::new(prefix, device_dir);
    daemon.screen_off = screen_watch.screen_off;
    daemon.scan_input_dir();

    enum FdTag {
        Listener,
        Inotify,
        PowerScreen,
        Physical(PathBuf),
        Vpad(u8),
        Client(u64),
    }

    while !STOP_REQUESTED.load(Ordering::Relaxed) {
        screen_watch.reconnect_if_needed();
        // `/dev/input` may not exist yet at early boot on devices without built-in
        // input nodes (e.g. QEMU virt or docked setups before the first USB/BT pad).
        // Retry attaching inotify until it exists, then scan immediately.
        if inotify_fd.is_none() {
            if let Some(ifd) = create_inotify_input_watch() {
                inotify_fd = Some(ifd);
                daemon.scan_input_dir();
                daemon.ensure_managed_permissions();
            }
        }

        let mut pfds: Vec<libc::pollfd> = Vec::new();
        let mut tags: Vec<FdTag> = Vec::new();

        pfds.push(libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        tags.push(FdTag::Listener);

        if let Some(ifd) = inotify_fd {
            pfds.push(libc::pollfd { fd: ifd, events: libc::POLLIN, revents: 0 });
            tags.push(FdTag::Inotify);
        }

        if let Some(pfd) = screen_watch.raw_fd() {
            pfds.push(libc::pollfd { fd: pfd, events: libc::POLLIN, revents: 0 });
            tags.push(FdTag::PowerScreen);
        }

        let phys_paths: Vec<PathBuf> = daemon.nodes.keys().cloned().collect();
        for p in phys_paths {
            if let Some(n) = daemon.nodes.get(&p) {
                pfds.push(libc::pollfd { fd: n.file.as_raw_fd(), events: libc::POLLIN, revents: 0 });
                tags.push(FdTag::Physical(p));
            }
        }

        for (&slot, vpad) in &daemon.vpads {
            pfds.push(libc::pollfd { fd: vpad.raw_fd(), events: libc::POLLIN, revents: 0 });
            tags.push(FdTag::Vpad(slot));
        }

        for client in &daemon.clients {
            pfds.push(libc::pollfd { fd: client.stream.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            tags.push(FdTag::Client(client.id));
        }

        let base_timeout_ms = if inotify_fd.is_none() { 100 } else { 500 };
        let timeout_ms = daemon.virtual_fn.poll_timeout_ms(base_timeout_ms, Instant::now());
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if rc == 0 {
            if daemon.virtual_fn.has_due_deadline(Instant::now()) {
                daemon.reconcile_vpads();
            }
            if !daemon.screen_off && daemon.retry_ungrabbed_nodes() {
                daemon.resync_all_from_kernel();
            }
            continue;
        }

        let mut need_rescan = false;
        let mut dead_clients: HashSet<u64> = HashSet::new();

        for (pfd, tag) in pfds.iter().zip(tags.into_iter()) {
            if pfd.revents == 0 {
                continue;
            }
            match tag {
                FdTag::Listener => loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if !matches!(gizlet_base::users::peer_uid(&stream), Ok(0)) {
                                continue;
                            }
                            let _ = stream.set_nonblocking(true);
                            if daemon.clients.len() < MAX_IPC_CLIENTS {
                                let id = daemon.next_client_id;
                                daemon.next_client_id = daemon.next_client_id.wrapping_add(1).max(1);
                                // Do not send an unsolicited snapshot before reading: one-shot
                                // callers (`send_command_oneshot`) write a command and close
                                // immediately, while persistent clients request `GetState`.
                                daemon.clients.push(IpcClient {
                                    id,
                                    stream,
                                    buf: Vec::new(),
                                    subscribed_state: false,
                                    subscribe_raw: false,
                                });
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                },
                FdTag::Inotify => {
                    let mut watch_dropped = false;
                    if let Some(ifd) = inotify_fd {
                        let mut ibuf = [0u8; 4096];
                        loop {
                            let n = unsafe { libc::read(ifd, ibuf.as_mut_ptr().cast(), ibuf.len()) };
                            if n <= 0 {
                                break;
                            }
                            let mut off = 0usize;
                            let total = n as usize;
                            let hdr_len = std::mem::size_of::<libc::inotify_event>();
                            while off + hdr_len <= total {
                                let ev = unsafe {
                                    std::ptr::read_unaligned(ibuf.as_ptr().add(off).cast::<libc::inotify_event>())
                                };
                                if (ev.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED)) != 0 {
                                    watch_dropped = true;
                                }
                                off += hdr_len + ev.len as usize;
                            }
                        }
                    }
                    if watch_dropped {
                        if let Some(ifd) = inotify_fd.take() {
                            unsafe { libc::close(ifd) };
                        }
                    }
                    need_rescan = true;
                }
                FdTag::PowerScreen => {
                    if let Some(off) = screen_watch.poll_read() {
                        if off != daemon.screen_off {
                            daemon.screen_off = off;
                            if off {
                                daemon.virtual_fn.reset_all();
                                daemon.reconcile_vpads();
                                for node in daemon.nodes.values_mut() {
                                    node.stop_rumble();
                                }
                            } else {
                                daemon.retry_ungrabbed_nodes();
                                daemon.resync_all_from_kernel();
                            }
                        }
                    }
                }
                FdTag::Physical(path) => {
                    daemon.handle_physical_readable(&path);
                }
                FdTag::Vpad(slot) => {
                    daemon.handle_vpad_ff(slot);
                }
                FdTag::Client(client_id) => {
                    let mut cmds = Vec::new();
                    let mut closed = false;
                    if let Some(c) = daemon.clients.iter_mut().find(|c| c.id == client_id) {
                        let mut tmp = [0u8; 1024];
                        loop {
                            match c.stream.read(&mut tmp) {
                                Ok(0) => {
                                    closed = true;
                                    break;
                                }
                                Ok(n) => {
                                    c.buf.extend_from_slice(&tmp[..n]);
                                    if c.buf.len() > MAX_IPC_LINE_BYTES {
                                        closed = true;
                                        break;
                                    }
                                    while let Some(pos) = c.buf.iter().position(|&b| b == b'\n') {
                                        let line: Vec<u8> = c.buf.drain(..=pos).collect();
                                        if let Ok(text) = std::str::from_utf8(&line) {
                                            if let Ok(cmd) = serde_json::from_str::<InputdCommand>(text.trim()) {
                                                cmds.push(cmd);
                                            }
                                        }
                                    }
                                }
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                Err(_) => {
                                    closed = true;
                                    break;
                                }
                            }
                        }
                    }
                    for cmd in cmds {
                        daemon.handle_ipc_command(client_id, cmd);
                    }
                    if closed {
                        dead_clients.insert(client_id);
                    }
                }
            }
        }

        if !dead_clients.is_empty() {
            let was_bypassed = daemon.is_virtual_fn_bypassed();
            let mut leases_changed = false;
            for &cid in &dead_clients {
                leases_changed |= daemon.overrides.on_client_disconnected(cid);
            }
            daemon.clients.retain(|c| !dead_clients.contains(&c.id));
            if leases_changed || was_bypassed != daemon.is_virtual_fn_bypassed() {
                daemon.reconcile_vpads();
            }
            if leases_changed {
                daemon.broadcast_state();
            }
        }
        if need_rescan {
            daemon.scan_input_dir();
            daemon.ensure_managed_permissions();
        }
        if daemon.virtual_fn.has_due_deadline(Instant::now()) {
            daemon.reconcile_vpads();
        }
    }

    if let Some(ifd) = inotify_fd {
        unsafe { libc::close(ifd) };
    }
    daemon.shutdown();
    Ok(())
}
