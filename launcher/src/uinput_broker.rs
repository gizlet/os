//! Per-app virtual input broker (`GIZLET_UINPUT_SOCK`) for unprivileged apps.
//!
//! `/dev/uinput` stays strictly `0600 root:root` so apps cannot synthesize
//! arbitrary input events or spoof system/confirmation keys. While an app runs
//! without root (`run_as.is_some()`), root-side `gizlet run` listens on a
//! dedicated Unix domain socket at `/run/gizlet/uinput/<short_hash>-<pid>.sock`
//! (mode `0600`, owned by the app's UID, with mandatory `SO_PEERCRED` verification
//! on every connection).
//!
//! The broker enforces:
//! - Strict `SO_PEERCRED` peer UID matching (`cred.uid == expected_uid`).
//! - At most [`MAX_DEVICES`] (`4`) concurrent virtual devices per broker.
//! - Newline-delimited ASCII wire protocol v1 (max [`MAX_LINE_BYTES`] = 512 bytes):
//!   - `PING\n` -> `PONG\n`
//!   - `CREATE <kind> <name>\n` -> `OK\n` | `ERR <reason>\n`
//!   - `EV <type_u16> <code_u16> <value_i32>\n` -> zero-reply fast path
//!   - `DESTROY\n` -> `OK\n`
//! - Strict per-kind `EV_*` and key allowlists, **never** registering or
//!   forwarding system-reserved keys (`KEY_POWER`, `BTN_MODE`, `KEY_VOLUMEUP`,
//!   `KEY_VOLUMEDOWN`, `KEY_MUTE`, `KEY_SLEEP`, `KEY_SYSRQ`, `KEY_RFKILL`,
//!   `KEY_BRIGHTNESS*`, etc.).
//! - Immediate `UI_DEV_DESTROY` + fd close on client disconnect or broker drop,
//!   plus inode-checked socket unlink.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Environment variable naming the per-app uinput broker Unix socket.
pub const UINPUT_SOCK_ENV: &str = "GIZLET_UINPUT_SOCK";
/// Maximum concurrent virtual input devices (and active connections) per broker.
pub const MAX_DEVICES: usize = 4;
/// Maximum wire protocol line length in bytes (including trailing `\n`).
pub const MAX_LINE_BYTES: usize = 512;
/// Directory holding per-app uinput broker sockets (`0755 root:root`).
const DIR: &str = "/run/gizlet/uinput";
/// Cap on concurrent short drainers for limit-rejected connections.
const MAX_REJECT_DRAINERS: usize = 8;

/// Dedicated Linux `input_id` assigned to broker-created virtual devices so
/// privileged OS input consumers (`confirm`, `supervise`, `sysui`) can ignore
/// untrusted app-synthesized devices.
pub const BUS_VIRTUAL: u16 = 0x06;
pub const BROKER_VENDOR_ID: u16 = 0x475a; // "GZ"
pub const BROKER_PRODUCT_ID: u16 = 0x5549; // "UI"
pub const BROKER_VERSION: u16 = 1;
#[cfg(target_os = "linux")]
const BROKER_PHYS: &std::ffi::CStr = c"gizlet-uinput-broker";

// Linux evdev event types (`linux/input-event-codes.h`).
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;

pub const SYN_REPORT: u16 = 0x00;

// Allowed relative mouse axes.
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;

pub const ALLOWED_REL_CODES: [u16; 6] = [
    REL_X,
    REL_Y,
    REL_HWHEEL,
    REL_WHEEL,
    REL_WHEEL_HI_RES,
    REL_HWHEEL_HI_RES,
];

// Allowed gamepad absolute axes: `(code, min, max, fuzz, flat)`.
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;

pub const GAMEPAD_ABS_AXES: [(u16, i32, i32, i32, i32); 8] = [
    (ABS_X, -32768, 32767, 16, 128),
    (ABS_Y, -32768, 32767, 16, 128),
    (ABS_Z, 0, 255, 0, 0),
    (ABS_RX, -32768, 32767, 16, 128),
    (ABS_RY, -32768, 32767, 16, 128),
    (ABS_RZ, 0, 255, 0, 0),
    (ABS_HAT0X, -1, 1, 0, 0),
    (ABS_HAT0Y, -1, 1, 0, 0),
];

// Console shortcut modifier/trigger keys tracked across broker devices.
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_F1: u16 = 59;
pub const KEY_F10: u16 = 68;
pub const KEY_SCROLLLOCK: u16 = 70;
pub const KEY_KPDOT: u16 = 83;
pub const KEY_F11: u16 = 87;
pub const KEY_F12: u16 = 88;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_DELETE: u16 = 111;

// Forbidden system-reserved keys (`linux/input-event-codes.h`).
pub const KEY_SYSRQ: u16 = 99;
pub const KEY_MUTE: u16 = 113;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_POWER: u16 = 116;
pub const KEY_SLEEP: u16 = 142;
pub const KEY_WAKEUP: u16 = 143;
pub const KEY_SCREENLOCK: u16 = 152;
pub const KEY_NEXTSONG: u16 = 163;
pub const KEY_PLAYPAUSE: u16 = 164;
pub const KEY_PREVIOUSSONG: u16 = 165;
pub const KEY_STOPCD: u16 = 166;
pub const KEY_HOMEPAGE: u16 = 172;
pub const KEY_PLAYCD: u16 = 200;
pub const KEY_PAUSECD: u16 = 201;
pub const KEY_SUSPEND: u16 = 205;
pub const KEY_BRIGHTNESSDOWN: u16 = 224;
pub const KEY_BRIGHTNESSUP: u16 = 225;
pub const KEY_RFKILL: u16 = 247;
pub const KEY_MICMUTE: u16 = 248;
pub const BTN_MODE: u16 = 316;
pub const KEY_POWER2: u16 = 356;
pub const KEY_RESTART: u16 = 408;

/// Keys that no virtual device created through this broker may ever register or emit.
pub const FORBIDDEN_KEYS: &[u16] = &[
    KEY_SCROLLLOCK,
    KEY_SYSRQ,
    KEY_MUTE,
    KEY_VOLUMEDOWN,
    KEY_VOLUMEUP,
    KEY_POWER,
    KEY_SLEEP,
    KEY_WAKEUP,
    KEY_SCREENLOCK,
    KEY_NEXTSONG,
    KEY_PLAYPAUSE,
    KEY_PREVIOUSSONG,
    KEY_STOPCD,
    KEY_HOMEPAGE,
    KEY_PLAYCD,
    KEY_PAUSECD,
    KEY_SUSPEND,
    KEY_BRIGHTNESSDOWN,
    KEY_BRIGHTNESSUP,
    KEY_RFKILL,
    KEY_MICMUTE,
    BTN_MODE,
    KEY_POWER2,
    KEY_RESTART,
];

/// Returns true if `code` is a forbidden system-reserved key.
pub fn is_forbidden_key(code: u16) -> bool {
    FORBIDDEN_KEYS.contains(&code)
}

/// Returns true if an `input_id` tuple identifies a virtual device created by this broker.
pub fn is_broker_device_id(bustype: u16, vendor: u16, product: u16) -> bool {
    bustype == BUS_VIRTUAL && vendor == BROKER_VENDOR_ID && product == BROKER_PRODUCT_ID
}

/// Queries `EVIOCGID` on an open evdev file descriptor and returns true if it
/// belongs to a virtual device created by this broker.
#[cfg(target_os = "linux")]
pub fn is_broker_device_fd(fd: libc::c_int) -> bool {
    const EVIOCGID: libc::c_ulong = 0x8008_4502;
    let mut id = [0u16; 4];
    if unsafe { libc::ioctl(fd, EVIOCGID as _, id.as_mut_ptr()) } < 0 {
        return false;
    }
    is_broker_device_id(id[0], id[1], id[2])
}

/// Supported virtual input device profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Keyboard,
    Mouse,
    Combo,
    Gamepad,
}

impl DeviceKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "keyboard" => Some(Self::Keyboard),
            "mouse" => Some(Self::Mouse),
            "combo" => Some(Self::Combo),
            "gamepad" => Some(Self::Gamepad),
            _ => None,
        }
    }

    pub fn allowed_ev_types(self) -> &'static [u16] {
        match self {
            Self::Keyboard => &[EV_SYN, EV_KEY],
            Self::Mouse | Self::Combo => &[EV_SYN, EV_KEY, EV_REL],
            Self::Gamepad => &[EV_SYN, EV_KEY, EV_ABS],
        }
    }

    pub fn allows_key(self, code: u16) -> bool {
        if is_forbidden_key(code) {
            return false;
        }
        match self {
            Self::Keyboard => (1..=248).contains(&code),
            Self::Mouse => (272..=276).contains(&code),
            Self::Combo => (1..=248).contains(&code) || (272..=276).contains(&code),
            Self::Gamepad => (304..=318).contains(&code) || (544..=547).contains(&code),
        }
    }

    pub fn allowed_keys(self) -> Vec<u16> {
        let mut keys = Vec::new();
        match self {
            Self::Keyboard => {
                for code in 1..=248u16 {
                    if self.allows_key(code) {
                        keys.push(code);
                    }
                }
            }
            Self::Mouse => {
                for code in 272..=276u16 {
                    if self.allows_key(code) {
                        keys.push(code);
                    }
                }
            }
            Self::Combo => {
                for code in 1..=248u16 {
                    if self.allows_key(code) {
                        keys.push(code);
                    }
                }
                for code in 272..=276u16 {
                    if self.allows_key(code) {
                        keys.push(code);
                    }
                }
            }
            Self::Gamepad => {
                for code in 304..=318u16 {
                    if self.allows_key(code) {
                        keys.push(code);
                    }
                }
                for code in 544..=547u16 {
                    if self.allows_key(code) {
                        keys.push(code);
                    }
                }
            }
        }
        keys
    }

    pub fn allows_rel(self, code: u16) -> bool {
        matches!(self, Self::Mouse | Self::Combo) && ALLOWED_REL_CODES.contains(&code)
    }

    pub fn allows_abs(self, code: u16) -> bool {
        self == Self::Gamepad && GAMEPAD_ABS_AXES.iter().any(|(c, ..)| *c == code)
    }

    pub fn allows_event(self, ev_type: u16, code: u16, value: i32) -> bool {
        match ev_type {
            EV_SYN => code == SYN_REPORT && value == 0,
            EV_KEY => (0..=2).contains(&value) && self.allows_key(code),
            EV_REL => self.allows_rel(code),
            EV_ABS => self.allows_abs(code),
            _ => false,
        }
    }
}

/// Validates a virtual device name: 1..=64 printable ASCII bytes (`0x20..=0x7e`),
/// rejecting control characters and whitespace-only names.
pub fn validate_name(name: &str) -> Result<&str, &'static str> {
    if name.is_empty() || name.len() > 64 {
        return Err("name must be 1..=64 printable ASCII bytes");
    }
    if !name.bytes().all(|b| (0x20..=0x7e).contains(&b)) || name.trim().is_empty() {
        return Err("name must contain only printable ASCII");
    }
    Ok(name)
}

/// Parameters describing a virtual device to create on the backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSpec {
    pub kind: DeviceKind,
    pub name: String,
    pub ev_types: Vec<u16>,
    pub keys: Vec<u16>,
    pub rels: Vec<u16>,
    pub abs: Vec<(u16, i32, i32, i32, i32)>,
}

impl DeviceSpec {
    pub fn for_kind(kind: DeviceKind, name: &str) -> Self {
        let rels = if matches!(kind, DeviceKind::Mouse | DeviceKind::Combo) {
            ALLOWED_REL_CODES.to_vec()
        } else {
            Vec::new()
        };
        let abs = if kind == DeviceKind::Gamepad {
            GAMEPAD_ABS_AXES.to_vec()
        } else {
            Vec::new()
        };
        Self {
            kind,
            name: name.to_owned(),
            ev_types: kind.allowed_ev_types().to_vec(),
            keys: kind.allowed_keys(),
            rels,
            abs,
        }
    }
}

/// A live virtual input device handle owned by one client connection.
pub trait UinputDevice: Send {
    fn write_event(&mut self, ev_type: u16, code: u16, value: i32) -> io::Result<()>;
    fn destroy(&mut self);
}

/// Pluggable backend creating virtual devices (real `/dev/uinput` on Linux, or mock in tests).
pub trait UinputBackend: Send + Sync + 'static {
    fn create(&self, spec: &DeviceSpec) -> io::Result<Box<dyn UinputDevice>>;
}

/// Production backend backed by Linux `/dev/uinput`.
#[derive(Default)]
pub struct LinuxUinputBackend;

#[cfg(target_os = "linux")]
mod linux_uinput {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::OpenOptionsExt;

    const IOC_NONE: u32 = 0;
    const IOC_WRITE: u32 = 1;
    const UINPUT_BASE: u8 = b'U';

    const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
        ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InputId {
        bustype: u16,
        vendor: u16,
        product: u16,
        version: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UinputSetup {
        id: InputId,
        name: [libc::c_char; 80],
        ff_effects_max: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InputAbsinfo {
        value: i32,
        minimum: i32,
        maximum: i32,
        fuzz: i32,
        flat: i32,
        resolution: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UinputAbsSetup {
        code: u16,
        absinfo: InputAbsinfo,
    }

    const _: () = assert!(std::mem::size_of::<InputId>() == 8);
    const _: () = assert!(std::mem::size_of::<UinputSetup>() == 92);
    const _: () = assert!(std::mem::size_of::<InputAbsinfo>() == 24);
    const _: () = assert!(std::mem::size_of::<UinputAbsSetup>() == 28);

    const UI_DEV_CREATE: libc::c_ulong = ioc(IOC_NONE, UINPUT_BASE, 1, 0);
    const UI_DEV_DESTROY: libc::c_ulong = ioc(IOC_NONE, UINPUT_BASE, 2, 0);
    const UI_DEV_SETUP: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 3, std::mem::size_of::<UinputSetup>());
    const UI_ABS_SETUP: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 4, std::mem::size_of::<UinputAbsSetup>());
    const UI_SET_EVBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 100, std::mem::size_of::<libc::c_int>());
    const UI_SET_KEYBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 101, std::mem::size_of::<libc::c_int>());
    const UI_SET_RELBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 102, std::mem::size_of::<libc::c_int>());
    const UI_SET_ABSBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 103, std::mem::size_of::<libc::c_int>());
    const UI_SET_PHYS: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 108, std::mem::size_of::<*const libc::c_char>());

    fn ioctl_int(fd: libc::c_int, req: libc::c_ulong, val: libc::c_int) -> io::Result<()> {
        if unsafe { libc::ioctl(fd, req as _, val) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub struct LinuxUinputDevice {
        fd: Option<OwnedFd>,
        created: bool,
    }

    impl UinputDevice for LinuxUinputDevice {
        fn write_event(&mut self, ev_type: u16, code: u16, value: i32) -> io::Result<()> {
            let Some(fd) = self.fd.as_ref() else {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "uinput device destroyed"));
            };
            let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
            ev.type_ = ev_type;
            ev.code = code;
            ev.value = value;
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&ev as *const libc::input_event).cast::<u8>(),
                    std::mem::size_of::<libc::input_event>(),
                )
            };
            let mut written = 0;
            while written < bytes.len() {
                let n = unsafe {
                    libc::write(
                        fd.as_raw_fd(),
                        bytes[written..].as_ptr().cast(),
                        bytes.len() - written,
                    )
                };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "short write to /dev/uinput"));
                }
                written += n as usize;
            }
            Ok(())
        }

        fn destroy(&mut self) {
            if let Some(fd) = self.fd.take() {
                if self.created {
                    self.created = false;
                    // SAFETY: valid open /dev/uinput descriptor with a created virtual device.
                    unsafe { libc::ioctl(fd.as_raw_fd(), UI_DEV_DESTROY as _) };
                }
                drop(fd);
            }
        }
    }

    impl Drop for LinuxUinputDevice {
        fn drop(&mut self) {
            self.destroy();
        }
    }

    impl UinputBackend for LinuxUinputBackend {
        fn create(&self, spec: &DeviceSpec) -> io::Result<Box<dyn UinputDevice>> {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open("/dev/uinput")?;
            let fd = OwnedFd::from(file);
            let raw = fd.as_raw_fd();

            for &ev_type in &spec.ev_types {
                ioctl_int(raw, UI_SET_EVBIT, libc::c_int::from(ev_type))?;
            }
            for &key in &spec.keys {
                debug_assert!(!is_forbidden_key(key));
                ioctl_int(raw, UI_SET_KEYBIT, libc::c_int::from(key))?;
            }
            for &rel in &spec.rels {
                ioctl_int(raw, UI_SET_RELBIT, libc::c_int::from(rel))?;
            }
            for &(code, minimum, maximum, fuzz, flat) in &spec.abs {
                ioctl_int(raw, UI_SET_ABSBIT, libc::c_int::from(code))?;
                let abs_setup = UinputAbsSetup {
                    code,
                    absinfo: InputAbsinfo {
                        value: 0,
                        minimum,
                        maximum,
                        fuzz,
                        flat,
                        resolution: 0,
                    },
                };
                if unsafe { libc::ioctl(raw, UI_ABS_SETUP as _, &abs_setup as *const UinputAbsSetup) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }

            // Tag phys so privileged diagnostics and input scanners can identify broker devices.
            let _ = unsafe { libc::ioctl(raw, UI_SET_PHYS as _, BROKER_PHYS.as_ptr()) };

            let mut setup = UinputSetup {
                id: InputId {
                    bustype: BUS_VIRTUAL,
                    vendor: BROKER_VENDOR_ID,
                    product: BROKER_PRODUCT_ID,
                    version: BROKER_VERSION,
                },
                name: [0; 80],
                ff_effects_max: 0,
            };
            let name_bytes = spec.name.as_bytes();
            let copy_len = name_bytes.len().min(setup.name.len() - 1);
            for (dst, &src) in setup.name[..copy_len].iter_mut().zip(&name_bytes[..copy_len]) {
                *dst = src as libc::c_char;
            }
            if unsafe { libc::ioctl(raw, UI_DEV_SETUP as _, &setup as *const UinputSetup) } < 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { libc::ioctl(raw, UI_DEV_CREATE as _) } < 0 {
                return Err(io::Error::last_os_error());
            }

            Ok(Box::new(LinuxUinputDevice { fd: Some(fd), created: true }))
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl UinputBackend for LinuxUinputBackend {
    fn create(&self, _spec: &DeviceSpec) -> io::Result<Box<dyn UinputDevice>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "uinput is only supported on Linux"))
    }
}

/// Short hash of `app_id` used to build `/run/gizlet/uinput/<short_hash>-<pid>.sock`.
pub fn socket_hash(app_id: &str) -> String {
    crate::store::sha256_hex(app_id.as_bytes())[..16].to_string()
}

fn socket_ino(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).ok().map(|m| m.ino())
}

fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let ok = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if ok != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid) = (0, 0);
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
}

fn is_ctrl_key(code: u16) -> bool {
    matches!(code, KEY_LEFTCTRL | KEY_RIGHTCTRL)
}

fn is_alt_key(code: u16) -> bool {
    matches!(code, KEY_LEFTALT | KEY_RIGHTALT)
}

fn is_cad_trigger_key(code: u16) -> bool {
    matches!(code, KEY_DELETE | KEY_KPDOT)
}

fn is_vt_fn_key(code: u16) -> bool {
    (KEY_F1..=KEY_F10).contains(&code) || matches!(code, KEY_F11 | KEY_F12)
}

fn is_tracked_chord_key(code: u16) -> bool {
    is_ctrl_key(code) || is_alt_key(code) || is_cad_trigger_key(code) || is_vt_fn_key(code)
}

/// Tracks broker-wide pressed state for console-shortcut keys across all virtual
/// devices owned by a broker so neither a single keyboard nor two collaborating
/// virtual keyboards can synthesize `Ctrl+Alt+Delete`, `Ctrl+Alt+KPDot`, or
/// `(Ctrl+)Alt+F1..F12` VT switches.
#[derive(Default)]
struct ChordFilter {
    per_conn: HashMap<u64, BTreeSet<u16>>,
}

impl ChordFilter {
    fn filter_key(&mut self, conn_id: u64, code: u16, value: i32) -> bool {
        if !is_tracked_chord_key(code) {
            return true;
        }
        if value == 0 {
            if let Some(held) = self.per_conn.get_mut(&conn_id) {
                held.remove(&code);
                if held.is_empty() {
                    self.per_conn.remove(&conn_id);
                }
            }
            return true;
        }
        let mut any_ctrl = false;
        let mut any_alt = false;
        let mut any_cad = false;
        let mut any_vt_fn = false;
        for held in self.per_conn.values() {
            for &k in held {
                any_ctrl |= is_ctrl_key(k);
                any_alt |= is_alt_key(k);
                any_cad |= is_cad_trigger_key(k);
                any_vt_fn |= is_vt_fn_key(k);
            }
        }
        if (is_cad_trigger_key(code) && any_ctrl && any_alt)
            || (is_ctrl_key(code) && any_alt && any_cad)
            || (is_alt_key(code) && any_ctrl && any_cad)
            || (is_vt_fn_key(code) && any_alt)
            || (is_alt_key(code) && any_vt_fn)
        {
            return false;
        }
        self.per_conn.entry(conn_id).or_default().insert(code);
        true
    }

    fn clear_conn(&mut self, conn_id: u64) {
        self.per_conn.remove(&conn_id);
    }
}

/// Abstraction over Linux VT keyboard-mode ioctls (`VT_GETSTATE`, `KDGKBMODE`,
/// `KDSKBMODE`) so cross-process coordination can be unit-tested without a real VT.
trait VtKbdOps: Send + Sync + 'static {
    /// Returns `(active_vt, current_kbd_mode)` if a Linux VT console is present.
    fn get_active_mode(&self) -> Option<(u16, i64)>;
    /// Sets `KDSKBMODE` on `vt` (1-based `/dev/tty<vt>`).
    fn set_mode(&self, vt: u16, mode: i64) -> bool;
}

const K_OFF: i64 = 0x04;

#[cfg(target_os = "linux")]
struct LinuxVtKbdOps;

#[cfg(target_os = "linux")]
impl VtKbdOps for LinuxVtKbdOps {
    fn get_active_mode(&self) -> Option<(u16, i64)> {
        use std::os::unix::fs::OpenOptionsExt;

        const VT_GETSTATE: libc::c_ulong = 0x5603;
        const KDGKBMODE: libc::c_ulong = 0x4b44;

        #[repr(C)]
        struct VtStat {
            v_active: u16,
            v_signal: u16,
            v_state: u16,
        }

        if !crate::accounts::is_root() {
            return None;
        }
        let tty0 = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC)
            .open("/dev/tty0")
            .ok()?;
        let mut st = VtStat { v_active: 0, v_signal: 0, v_state: 0 };
        if unsafe { libc::ioctl(tty0.as_raw_fd(), VT_GETSTATE as _, &mut st as *mut VtStat) } != 0 || st.v_active == 0 {
            return None;
        }
        let tty = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC)
            .open(format!("/dev/tty{}", st.v_active))
            .ok()?;
        let mut mode: libc::c_long = 0;
        if unsafe { libc::ioctl(tty.as_raw_fd(), KDGKBMODE as _, &mut mode as *mut libc::c_long) } < 0 {
            return None;
        }
        Some((st.v_active, i64::from(mode)))
    }

    fn set_mode(&self, vt: u16, mode: i64) -> bool {
        use std::os::unix::fs::OpenOptionsExt;

        const KDSKBMODE: libc::c_ulong = 0x4b45;

        if !crate::accounts::is_root() || vt == 0 {
            return false;
        }
        let Ok(tty) = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC)
            .open(format!("/dev/tty{vt}"))
        else {
            return false;
        };
        unsafe { libc::ioctl(tty.as_raw_fd(), KDSKBMODE as _, mode as libc::c_long) == 0 }
    }
}

#[cfg(not(target_os = "linux"))]
struct LinuxVtKbdOps;

#[cfg(not(target_os = "linux"))]
impl VtKbdOps for LinuxVtKbdOps {
    fn get_active_mode(&self) -> Option<(u16, i64)> {
        None
    }

    fn set_mode(&self, _vt: u16, _mode: i64) -> bool {
        false
    }
}

/// Cross-process lease keeping the active Linux VT in `K_OFF` while *any*
/// `UinputBroker` process holds at least one active keyboard or combo device.
///
/// Coordinated with `flock` under `<socket_dir>/.vt-kbd` (`0700 root:root`):
/// - `mutex`: held exclusively during join/leave transitions.
/// - `users`: held shared by every broker process with active virtual keyboards.
/// - `saved`: `<vt> <prev_mode>` written by the first holder and restored +
///   removed only when the last holder leaves (`users.try_lock()` succeeds).
struct VtKbdLease {
    lock_dir: PathBuf,
    users: fs::File,
    ops: Arc<dyn VtKbdOps>,
}

impl VtKbdLease {
    fn open_lock(path: &Path) -> io::Result<fs::File> {
        fs::File::options().create(true).truncate(false).write(true).open(path)
    }

    fn parse_saved(text: &str) -> Option<(u16, i64)> {
        let mut parts = text.split_whitespace();
        let vt = parts.next()?.parse::<u16>().ok()?;
        let mode = parts.next()?.parse::<i64>().ok()?;
        if parts.next().is_some() || vt == 0 {
            return None;
        }
        Some((vt, mode))
    }

    fn acquire(lock_dir: &Path, ops: Arc<dyn VtKbdOps>) -> Option<Self> {
        crate::accounts::create_private_dir(lock_dir).ok()?;
        let mutex = Self::open_lock(&lock_dir.join("mutex")).ok()?;
        mutex.lock().ok()?;
        let users = Self::open_lock(&lock_dir.join("users")).ok()?;
        let first = users.try_lock().is_ok();
        users.lock_shared().ok()?;
        if first {
            let saved_path = lock_dir.join("saved");
            if let Some((vt, prev_mode)) = ops.get_active_mode() {
                if prev_mode != K_OFF {
                    if ops.set_mode(vt, K_OFF) {
                        let _ = fs::write(&saved_path, format!("{vt} {prev_mode}\n"));
                    }
                } else if let Ok(existing) = fs::read_to_string(&saved_path) {
                    // Keep saved state only if it matches the active VT from a prior crashed broker.
                    if Self::parse_saved(&existing).is_none_or(|(saved_vt, _)| saved_vt != vt) {
                        let _ = fs::remove_file(&saved_path);
                    }
                }
            }
        }
        drop(mutex);
        Some(Self { lock_dir: lock_dir.to_path_buf(), users, ops })
    }
}

impl Drop for VtKbdLease {
    fn drop(&mut self) {
        let Ok(mutex) = Self::open_lock(&self.lock_dir.join("mutex")) else { return };
        if mutex.lock().is_err() {
            return;
        }
        // Only the last broker holding a virtual keyboard restores the saved VT mode.
        let is_last = (0..10).any(|_| {
            if self.users.try_lock().is_ok() {
                true
            } else {
                std::thread::sleep(Duration::from_millis(5));
                false
            }
        });
        if is_last {
            let saved_path = self.lock_dir.join("saved");
            if let Ok(text) = fs::read_to_string(&saved_path) {
                if let Some((vt, prev_mode)) = Self::parse_saved(&text) {
                    let _ = self.ops.set_mode(vt, prev_mode);
                }
                let _ = fs::remove_file(&saved_path);
            }
        }
        drop(mutex);
    }
}

struct DeviceSlot {
    destroyed: bool,
    device: Option<(DeviceKind, Box<dyn UinputDevice>)>,
}

impl DeviceSlot {
    fn new() -> Self {
        Self { destroyed: false, device: None }
    }

    fn take_and_close(&mut self) -> Option<(DeviceKind, Box<dyn UinputDevice>)> {
        self.destroyed = true;
        self.device.take()
    }
}

struct ActiveConn {
    stream: UnixStream,
    slot: Arc<Mutex<DeviceSlot>>,
}

struct BrokerState {
    shutdown: bool,
    conns: HashMap<u64, ActiveConn>,
    chords: ChordFilter,
    vt_kbd_users: usize,
    vt_kbd_lease: Option<VtKbdLease>,
    vt_lock_dir: PathBuf,
    vt_ops: Arc<dyn VtKbdOps>,
}

impl BrokerState {
    fn acquire_vt_kbd(&mut self) {
        if self.vt_kbd_users == 0 && self.vt_kbd_lease.is_none() {
            self.vt_kbd_lease = VtKbdLease::acquire(&self.vt_lock_dir, Arc::clone(&self.vt_ops));
        }
        self.vt_kbd_users += 1;
    }

    fn release_vt_kbd(&mut self) {
        self.vt_kbd_users = self.vt_kbd_users.saturating_sub(1);
        if self.vt_kbd_users == 0 {
            self.vt_kbd_lease = None;
        }
    }
}

fn needs_vt_kbd_guard(kind: DeviceKind) -> bool {
    matches!(kind, DeviceKind::Keyboard | DeviceKind::Combo)
}

struct Shared {
    expected_uid: u32,
    app_id: String,
    backend: Arc<dyn UinputBackend>,
    state: Mutex<BrokerState>,
    next_conn_id: AtomicU64,
    reject_drainers: AtomicUsize,
}

/// Root-side virtual input broker bound for one running unprivileged app.
///
/// Dropping the broker immediately shuts down all active client connections,
/// calls `UI_DEV_DESTROY` and closes every `/dev/uinput` descriptor owned by
/// this broker, and removes its socket file (if its inode still matches).
pub struct UinputBroker {
    path: PathBuf,
    shared: Arc<Shared>,
    listener: UnixListener,
    ino: Option<u64>,
}

impl UinputBroker {
    /// Starts a broker for `caller_uid` / `app_id` under `/run/gizlet/uinput`.
    pub fn start(caller_uid: u32, app_id: &str) -> io::Result<Self> {
        Self::start_with_backend(Path::new(DIR), caller_uid, app_id, Arc::new(LinuxUinputBackend))
    }

    /// Starts a broker in `dir` with an injectable [`UinputBackend`] (used by tests).
    pub fn start_with_backend(
        dir: &Path,
        caller_uid: u32,
        app_id: &str,
        backend: Arc<dyn UinputBackend>,
    ) -> io::Result<Self> {
        Self::start_with_backends(dir, caller_uid, app_id, backend, Arc::new(LinuxVtKbdOps))
    }

    fn start_with_backends(
        dir: &Path,
        caller_uid: u32,
        app_id: &str,
        backend: Arc<dyn UinputBackend>,
        vt_ops: Arc<dyn VtKbdOps>,
    ) -> io::Result<Self> {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        crate::accounts::create_traversable_parents(dir)?;
        fs::create_dir_all(dir)?;
        if crate::accounts::is_root() {
            crate::layout::fix_dir(dir, 0, 0, 0o755)?;
        }

        let hash = socket_hash(app_id);
        let pid = std::process::id();
        let primary = dir.join(format!("{hash}-{pid}.sock"));
        let path = if UnixStream::connect(&primary).is_ok() {
            dir.join(format!("{hash}-{pid}-{}.sock", SEQUENCE.fetch_add(1, Ordering::Relaxed)))
        } else {
            primary
        };
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let vt_lock_dir = dir.join(".vt-kbd");
        let setup = (|| -> io::Result<(Arc<Shared>, Option<u64>)> {
            if crate::accounts::is_root() {
                std::os::unix::fs::lchown(&path, Some(caller_uid), Some(caller_uid))?;
            }
            crate::accounts::set_mode(&path, 0o600)?;

            let shared = Arc::new(Shared {
                expected_uid: caller_uid,
                app_id: app_id.to_owned(),
                backend,
                state: Mutex::new(BrokerState {
                    shutdown: false,
                    conns: HashMap::new(),
                    chords: ChordFilter::default(),
                    vt_kbd_users: 0,
                    vt_kbd_lease: None,
                    vt_lock_dir,
                    vt_ops,
                }),
                next_conn_id: AtomicU64::new(1),
                reject_drainers: AtomicUsize::new(0),
            });
            let accepting = listener.try_clone()?;
            let serving = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("uinput-broker".into())
                .spawn(move || accept_loop(accepting, serving))?;

            let ino = socket_ino(&path);
            Ok((shared, ino))
        })();
        match setup {
            Ok((shared, ino)) => Ok(Self { path, shared, listener, ino }),
            Err(err) => {
                let _ = fs::remove_file(&path);
                Err(err)
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for UinputBroker {
    fn drop(&mut self) {
        let (active, vt_lease) = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            state.chords.per_conn.clear();
            state.vt_kbd_users = 0;
            (state.conns.drain().map(|(_, conn)| conn).collect::<Vec<_>>(), state.vt_kbd_lease.take())
        };
        if self.ino.is_some() && socket_ino(&self.path) == self.ino {
            let _ = fs::remove_file(&self.path);
        }
        // SAFETY: the listener's own descriptor; accept fails and its thread exits.
        unsafe { libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR) };
        for conn in active {
            let _ = conn.stream.shutdown(Shutdown::Both);
            let dev = conn.slot.lock().unwrap_or_else(|e| e.into_inner()).take_and_close();
            if let Some((_, mut dev)) = dev {
                dev.destroy();
            }
        }
        // Restore VT keyboard mode only after every virtual keyboard has been destroyed.
        drop(vt_lease);
    }
}

fn accept_loop(listener: UnixListener, shared: Arc<Shared>) {
    for incoming in listener.incoming() {
        match incoming {
            Ok(mut stream) => {
                match peer_uid(&stream) {
                    Ok(uid) if uid == shared.expected_uid => {}
                    Ok(_) | Err(_) => {
                        let _ = stream.write_all(b"ERR unauthorized\n");
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                }
                let registration = {
                    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.shutdown {
                        break;
                    }
                    if state.conns.len() >= MAX_DEVICES {
                        None
                    } else if let Ok(handle_stream) = stream.try_clone() {
                        let conn_id = shared.next_conn_id.fetch_add(1, Ordering::Relaxed);
                        let slot = Arc::new(Mutex::new(DeviceSlot::new()));
                        state.conns.insert(conn_id, ActiveConn { stream: handle_stream, slot: Arc::clone(&slot) });
                        Some((conn_id, slot))
                    } else {
                        let _ = stream.write_all(b"ERR internal\n");
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                };
                match registration {
                    Some((conn_id, slot)) => {
                        let shared_conn = Arc::clone(&shared);
                        if std::thread::Builder::new()
                            .name(format!("uinput-conn-{conn_id}"))
                            .spawn(move || serve_conn(shared_conn, conn_id, stream, slot))
                            .is_err()
                        {
                            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.conns.remove(&conn_id);
                        }
                    }
                    None => reject_limit(Arc::clone(&shared), stream),
                }
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL) | Some(libc::EBADF)) => break,
            Err(_) => {
                if shared.state.lock().unwrap_or_else(|e| e.into_inner()).shutdown {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn reject_limit(shared: Arc<Shared>, mut stream: UnixStream) {
    let _ = stream.write_all(b"ERR limit\n");
    let _ = stream.shutdown(Shutdown::Write);
    // Keep the read half open very briefly (bounded concurrency) so clients that
    // write `CREATE ...` immediately after connect still read `ERR limit\n`
    // without racing into `EPIPE`.
    if shared.reject_drainers.fetch_add(1, Ordering::Relaxed) < MAX_REJECT_DRAINERS {
        let shared_drain = Arc::clone(&shared);
        if std::thread::Builder::new()
            .name("uinput-reject".into())
            .spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let mut scratch = [0u8; 256];
                while matches!(stream.read(&mut scratch), Ok(n) if n > 0) {}
                shared_drain.reject_drainers.fetch_sub(1, Ordering::Relaxed);
            })
            .is_err()
        {
            shared.reject_drainers.fetch_sub(1, Ordering::Relaxed);
        }
    } else {
        shared.reject_drainers.fetch_sub(1, Ordering::Relaxed);
    }
}

struct ConnGuard {
    shared: Arc<Shared>,
    conn_id: u64,
    slot: Arc<Mutex<DeviceSlot>>,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let dev = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take_and_close();
        let had_vt_kbd = dev.as_ref().is_some_and(|(kind, _)| needs_vt_kbd_guard(*kind));
        if let Some((_, mut dev)) = dev {
            dev.destroy();
        }
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.conns.remove(&self.conn_id);
        state.chords.clear_conn(self.conn_id);
        if had_vt_kbd {
            state.release_vt_kbd();
        }
    }
}

enum ReadLineError {
    TooLong,
    Io,
}

struct BoundedLineReader {
    stream: UnixStream,
    buf: Vec<u8>,
}

impl BoundedLineReader {
    fn new(stream: UnixStream) -> Self {
        Self { stream, buf: Vec::with_capacity(1024) }
    }

    fn read_line(&mut self) -> Result<Option<Vec<u8>>, ReadLineError> {
        loop {
            if let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
                if nl + 1 > MAX_LINE_BYTES {
                    return Err(ReadLineError::TooLong);
                }
                let mut line: Vec<u8> = self.buf.drain(..=nl).collect();
                line.pop(); // remove '\n'
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            if self.buf.len() >= MAX_LINE_BYTES {
                return Err(ReadLineError::TooLong);
            }
            let mut tmp = [0u8; 1024];
            match self.stream.read(&mut tmp) {
                Ok(0) => return Ok(None),
                Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(ReadLineError::Io),
            }
        }
    }

    fn write_reply(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stream.write_all(bytes)
    }
}

struct WarnLimiter {
    count: u32,
    last: Option<Instant>,
}

impl WarnLimiter {
    fn new() -> Self {
        Self { count: 0, last: None }
    }

    fn should_log(&mut self) -> bool {
        let now = Instant::now();
        if self.count < 5 || self.last.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(5)) {
            self.count = self.count.saturating_add(1);
            self.last = Some(now);
            true
        } else {
            false
        }
    }
}

fn sanitize_err(err: &str) -> String {
    let mut out = String::with_capacity(err.len().min(120));
    for b in err.bytes() {
        if out.len() >= 120 {
            break;
        }
        if (0x20..=0x7e).contains(&b) {
            out.push(b as char);
        } else if matches!(b, b'\r' | b'\n' | b'\t') {
            out.push(' ');
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "uinput error".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn parse_ev_args(rest: &str) -> Option<(u16, u16, i32)> {
    let mut parts = rest.split(' ');
    let ty = parts.next()?.parse::<u16>().ok()?;
    let code = parts.next()?.parse::<u16>().ok()?;
    let val = parts.next()?.parse::<i32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((ty, code, val))
}

fn serve_conn(shared: Arc<Shared>, conn_id: u64, stream: UnixStream, slot: Arc<Mutex<DeviceSlot>>) {
    let _guard = ConnGuard { shared: Arc::clone(&shared), conn_id, slot: Arc::clone(&slot) };
    let mut reader = BoundedLineReader::new(stream);
    let mut warn = WarnLimiter::new();

    loop {
        let raw = match reader.read_line() {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(ReadLineError::TooLong) => {
                let _ = reader.write_reply(b"ERR line too long\n");
                break;
            }
            Err(ReadLineError::Io) => break,
        };

        if !raw.is_ascii() {
            if reader.write_reply(b"ERR invalid\n").is_err() {
                break;
            }
            continue;
        }
        let line = match std::str::from_utf8(&raw) {
            Ok(s) => s,
            Err(_) => {
                if reader.write_reply(b"ERR invalid\n").is_err() {
                    break;
                }
                continue;
            }
        };

        if line == "PING" {
            if reader.write_reply(b"PONG\n").is_err() {
                break;
            }
            continue;
        }

        if line == "DESTROY" {
            let dev = slot.lock().unwrap_or_else(|e| e.into_inner()).device.take();
            let had_vt_kbd = dev.as_ref().is_some_and(|(kind, _)| needs_vt_kbd_guard(*kind));
            if let Some((_, mut dev)) = dev {
                dev.destroy();
            }
            {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.chords.clear_conn(conn_id);
                if had_vt_kbd {
                    state.release_vt_kbd();
                }
            }
            if reader.write_reply(b"OK\n").is_err() {
                break;
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("EV ") {
            let Some((ev_type, code, value)) = parse_ev_args(rest) else {
                if warn.should_log() {
                    eprintln!("gizlet uinput-broker ({}): dropped malformed EV line", shared.app_id);
                }
                continue;
            };
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.destroyed {
                break;
            }
            match guard.device.as_mut() {
                Some((kind, dev)) if kind.allows_event(ev_type, code, value) => {
                    let chord_allowed = if ev_type == EV_KEY && is_tracked_chord_key(code) {
                        shared
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .chords
                            .filter_key(conn_id, code, value)
                    } else {
                        true
                    };
                    if !chord_allowed {
                        if warn.should_log() {
                            eprintln!(
                                "gizlet uinput-broker ({}): dropped console shortcut chord code={code} value={value}",
                                shared.app_id
                            );
                        }
                        continue;
                    }
                    if let Err(err) = dev.write_event(ev_type, code, value) {
                        if warn.should_log() {
                            eprintln!("gizlet uinput-broker ({}): write failed: {err}", shared.app_id);
                        }
                    }
                }
                Some(_) => {
                    if warn.should_log() {
                        eprintln!(
                            "gizlet uinput-broker ({}): dropped disallowed event type={ev_type} code={code} value={value}",
                            shared.app_id
                        );
                    }
                }
                None => {
                    if warn.should_log() {
                        eprintln!("gizlet uinput-broker ({}): dropped EV before CREATE", shared.app_id);
                    }
                }
            }
            continue;
        }

        if line == "EV" {
            if warn.should_log() {
                eprintln!("gizlet uinput-broker ({}): dropped malformed EV line", shared.app_id);
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("CREATE ") {
            let Some((kind_str, name)) = rest.split_once(' ') else {
                if reader.write_reply(b"ERR usage: CREATE <kind> <name>\n").is_err() {
                    break;
                }
                continue;
            };
            let Some(kind) = DeviceKind::parse(kind_str) else {
                if reader.write_reply(b"ERR invalid kind\n").is_err() {
                    break;
                }
                continue;
            };
            if let Err(reason) = validate_name(name) {
                if reader.write_reply(format!("ERR {reason}\n").as_bytes()).is_err() {
                    break;
                }
                continue;
            }
            {
                let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                if guard.destroyed {
                    break;
                }
                if guard.device.is_some() {
                    drop(guard);
                    if reader.write_reply(b"ERR already created\n").is_err() {
                        break;
                    }
                    continue;
                }
            }
            let acquired_vt_kbd = if needs_vt_kbd_guard(kind) {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.shutdown {
                    break;
                }
                state.acquire_vt_kbd();
                true
            } else {
                false
            };
            let spec = DeviceSpec::for_kind(kind, name);
            match shared.backend.create(&spec) {
                Ok(mut dev) => {
                    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.destroyed {
                        drop(guard);
                        dev.destroy();
                        if acquired_vt_kbd {
                            shared.state.lock().unwrap_or_else(|e| e.into_inner()).release_vt_kbd();
                        }
                        break;
                    }
                    if guard.device.is_some() {
                        drop(guard);
                        dev.destroy();
                        if acquired_vt_kbd {
                            shared.state.lock().unwrap_or_else(|e| e.into_inner()).release_vt_kbd();
                        }
                        if reader.write_reply(b"ERR already created\n").is_err() {
                            break;
                        }
                        continue;
                    }
                    guard.device = Some((kind, dev));
                    drop(guard);
                    if reader.write_reply(b"OK\n").is_err() {
                        break;
                    }
                }
                Err(err) => {
                    if acquired_vt_kbd {
                        shared.state.lock().unwrap_or_else(|e| e.into_inner()).release_vt_kbd();
                    }
                    let msg = sanitize_err(&err.to_string());
                    if reader.write_reply(format!("ERR {msg}\n").as_bytes()).is_err() {
                        break;
                    }
                }
            }
            continue;
        }

        if line == "CREATE" {
            if reader.write_reply(b"ERR usage: CREATE <kind> <name>\n").is_err() {
                break;
            }
            continue;
        }

        if reader.write_reply(b"ERR unknown command\n").is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RecordedDevice {
        spec: DeviceSpec,
        events: Vec<(u16, u16, i32)>,
        destroyed: bool,
    }

    #[derive(Default)]
    struct MockState {
        devices: Vec<RecordedDevice>,
        fail_create: Option<String>,
    }

    struct MockBackend {
        state: Arc<Mutex<MockState>>,
    }

    impl MockBackend {
        fn new() -> (Arc<Self>, Arc<Mutex<MockState>>) {
            let state = Arc::new(Mutex::new(MockState::default()));
            (Arc::new(Self { state: Arc::clone(&state) }), state)
        }
    }

    struct MockDevice {
        idx: usize,
        state: Arc<Mutex<MockState>>,
    }

    impl UinputDevice for MockDevice {
        fn write_event(&mut self, ev_type: u16, code: u16, value: i32) -> io::Result<()> {
            self.state.lock().unwrap().devices[self.idx].events.push((ev_type, code, value));
            Ok(())
        }

        fn destroy(&mut self) {
            self.state.lock().unwrap().devices[self.idx].destroyed = true;
        }
    }

    impl UinputBackend for MockBackend {
        fn create(&self, spec: &DeviceSpec) -> io::Result<Box<dyn UinputDevice>> {
            let mut state = self.state.lock().unwrap();
            if let Some(msg) = &state.fail_create {
                return Err(io::Error::other(msg.clone()));
            }
            let idx = state.devices.len();
            state.devices.push(RecordedDevice {
                spec: spec.clone(),
                events: Vec::new(),
                destroyed: false,
            });
            Ok(Box::new(MockDevice { idx, state: Arc::clone(&self.state) }))
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let tag = &name[..name.len().min(3)];
        let dir = std::env::temp_dir().join(format!("gzu-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn current_uid() -> u32 {
        unsafe { libc::getuid() }
    }

    fn send_and_read(stream: &mut UnixStream, line: &str) -> String {
        stream.write_all(line.as_bytes()).unwrap();
        let mut reader = io::BufReader::new(stream.try_clone().unwrap());
        let mut out = String::new();
        reader.read_line(&mut out).unwrap();
        out
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        pred()
    }

    #[test]
    fn socket_path_and_permissions_match_spec() {
        let dir = temp_dir("path");
        let (backend, _) = MockBackend::new();
        let app_id = "dev.example.long-app-id-for-uinput-broker";
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), app_id, backend).unwrap();
        let expected_name = format!("{}-{}.sock", socket_hash(app_id), std::process::id());
        assert_eq!(broker.path(), dir.join(expected_name));
        let prod_path = format!("{DIR}/{}-{}.sock", socket_hash(app_id), u32::MAX);
        assert!(prod_path.len() < 80, "{prod_path} len {}", prod_path.len());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(broker.path()).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let path = broker.path().to_owned();
        drop(broker);
        assert!(!path.exists(), "socket unlinked on drop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_wrong_peer_uid_via_peercred() {
        let dir = temp_dir("peercred");
        let (backend, state) = MockBackend::new();
        let wrong_uid = current_uid().wrapping_add(1);
        let broker = UinputBroker::start_with_backend(&dir, wrong_uid, "dev.example.auth", backend).unwrap();
        let mut stream = UnixStream::connect(broker.path()).unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = String::new();
        let mut reader = io::BufReader::new(&mut stream);
        let n = reader.read_line(&mut buf).unwrap();
        assert!(n > 0 && buf.starts_with("ERR unauthorized"), "expected unauthorized, got {buf:?}");
        assert!(state.lock().unwrap().devices.is_empty());
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ping_create_ev_and_destroy_flow_with_strict_allowlist() {
        let dir = temp_dir("flow");
        let (backend, state) = MockBackend::new();
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), "dev.example.kbd", backend).unwrap();
        let mut stream = UnixStream::connect(broker.path()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        assert_eq!(send_and_read(&mut stream, "PING\n"), "PONG\n");
        // EV before CREATE is dropped silently and never breaks framing.
        stream.write_all(b"EV 1 30 1\nEV 0 0 0\n").unwrap();
        assert_eq!(send_and_read(&mut stream, "PING\n"), "PONG\n");

        assert_eq!(send_and_read(&mut stream, "CREATE keyboard Gizlet Virtual Keyboard\n"), "OK\n");
        // Second CREATE on the same connection is refused.
        assert!(send_and_read(&mut stream, "CREATE keyboard Second\n").starts_with("ERR already created"));

        // Verify no forbidden key was registered in the device spec!
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.devices.len(), 1);
            let spec = &guard.devices[0].spec;
            assert_eq!(spec.kind, DeviceKind::Keyboard);
            assert_eq!(spec.name, "Gizlet Virtual Keyboard");
            assert_eq!(spec.ev_types, vec![EV_SYN, EV_KEY]);
            assert!(spec.rels.is_empty());
            assert!(spec.abs.is_empty());
            assert!(spec.keys.contains(&30), "KEY_A must be registered");
            for &forbidden in FORBIDDEN_KEYS {
                assert!(!spec.keys.contains(&forbidden), "forbidden key {forbidden} must NEVER be registered");
            }
        }

        // Send allowed KEY_A press/release AND every forbidden key + disallowed types.
        stream.write_all(b"EV 1 30 1\nEV 0 0 0\n").unwrap();
        for &forbidden in FORBIDDEN_KEYS {
            stream.write_all(format!("EV 1 {forbidden} 1\nEV 1 {forbidden} 0\n").as_bytes()).unwrap();
        }
        // Also test mouse button & EV_REL & EV_ABS on a keyboard device: all must be dropped!
        stream.write_all(b"EV 1 272 1\nEV 1 304 1\nEV 2 0 10\nEV 3 0 100\nEV 1 30 99\nEV 0 1 0\n").unwrap();
        stream.write_all(b"EV 1 30 0\nEV 0 0 0\n").unwrap();
        // PING acts as an ordered flush barrier.
        assert_eq!(send_and_read(&mut stream, "PING\n"), "PONG\n");

        {
            let guard = state.lock().unwrap();
            assert_eq!(
                guard.devices[0].events,
                vec![(EV_KEY, 30, 1), (EV_SYN, 0, 0), (EV_KEY, 30, 0), (EV_SYN, 0, 0)]
            );
            assert!(!guard.devices[0].destroyed);
        }

        assert_eq!(send_and_read(&mut stream, "DESTROY\n"), "OK\n");
        assert!(state.lock().unwrap().devices[0].destroyed);

        // Idempotent DESTROY when no device is open still replies OK.
        assert_eq!(send_and_read(&mut stream, "DESTROY\n"), "OK\n");

        drop(stream);
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mouse_combo_and_gamepad_allowlists_and_forbidden_keys() {
        let dir = temp_dir("kinds");
        let (backend, state) = MockBackend::new();
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), "dev.example.kinds", backend).unwrap();

        // Mouse: BTN_LEFT..BTN_EXTRA + REL_*, rejects KEY_A and KEY_POWER.
        let mut mouse = UnixStream::connect(broker.path()).unwrap();
        assert_eq!(send_and_read(&mut mouse, "CREATE mouse Virtual Mouse\n"), "OK\n");
        mouse.write_all(b"EV 2 0 15\nEV 2 1 -8\nEV 2 8 1\nEV 1 272 1\nEV 1 30 1\nEV 1 116 1\nEV 3 0 10\nEV 0 0 0\n").unwrap();
        assert_eq!(send_and_read(&mut mouse, "PING\n"), "PONG\n");

        // Combo: keyboard + relative mouse, rejects gamepad buttons & forbidden keys.
        let mut combo = UnixStream::connect(broker.path()).unwrap();
        assert_eq!(send_and_read(&mut combo, "CREATE combo Combo Pad\n"), "OK\n");
        combo.write_all(b"EV 1 30 1\nEV 1 273 1\nEV 2 0 5\nEV 1 304 1\nEV 1 316 1\nEV 1 115 1\nEV 0 0 0\n").unwrap();
        assert_eq!(send_and_read(&mut combo, "PING\n"), "PONG\n");

        // Gamepad: BTN_SOUTH..BTN_THUMBR minus BTN_MODE (316) + BTN_DPAD_* + EV_ABS, rejects KEY_A & EV_REL & BTN_MODE.
        let mut pad = UnixStream::connect(broker.path()).unwrap();
        assert_eq!(send_and_read(&mut pad, "CREATE gamepad Virtual Pad\n"), "OK\n");
        pad.write_all(b"EV 1 304 1\nEV 1 316 1\nEV 1 544 1\nEV 1 30 1\nEV 3 0 -12000\nEV 3 16 1\nEV 2 0 5\nEV 0 0 0\n").unwrap();
        assert_eq!(send_and_read(&mut pad, "PING\n"), "PONG\n");

        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.devices.len(), 3);
            assert_eq!(
                guard.devices[0].events,
                vec![(EV_REL, 0, 15), (EV_REL, 1, -8), (EV_REL, 8, 1), (EV_KEY, 272, 1), (EV_SYN, 0, 0)]
            );
            assert_eq!(
                guard.devices[1].events,
                vec![(EV_KEY, 30, 1), (EV_KEY, 273, 1), (EV_REL, 0, 5), (EV_SYN, 0, 0)]
            );
            assert_eq!(
                guard.devices[2].events,
                vec![(EV_KEY, 304, 1), (EV_KEY, 544, 1), (EV_ABS, 0, -12000), (EV_ABS, 16, 1), (EV_SYN, 0, 0)]
            );
            for dev in &guard.devices {
                for &forbidden in FORBIDDEN_KEYS {
                    assert!(!dev.spec.keys.contains(&forbidden), "{:?} registered forbidden {forbidden}", dev.spec.kind);
                }
            }
            assert!(!guard.devices[2].spec.keys.contains(&BTN_MODE));
            assert!(guard.devices[2].spec.keys.contains(&304));
            assert!(guard.devices[2].spec.keys.contains(&318));
            assert!(guard.devices[2].spec.keys.contains(&544));
            assert!(guard.devices[2].spec.keys.contains(&547));
            assert_eq!(guard.devices[2].spec.abs.len(), GAMEPAD_ABS_AXES.len());
        }

        drop((mouse, combo, pad));
        assert!(wait_until(Duration::from_secs(2), || {
            state.lock().unwrap().devices.iter().all(|d| d.destroyed)
        }), "all devices must be destroyed immediately on client disconnect");

        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_max_four_concurrent_devices_and_recovers_after_disconnect() {
        let dir = temp_dir("limit");
        let (backend, state) = MockBackend::new();
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), "dev.example.limit", backend).unwrap();

        let mut clients = Vec::new();
        for i in 0..MAX_DEVICES {
            let mut c = UnixStream::connect(broker.path()).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            assert_eq!(send_and_read(&mut c, &format!("CREATE keyboard dev-{i}\n")), "OK\n");
            clients.push(c);
        }

        // 5th concurrent connection is rejected with ERR limit\n.
        let mut extra = UnixStream::connect(broker.path()).unwrap();
        extra.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut line = String::new();
        io::BufReader::new(&mut extra).read_line(&mut line).unwrap();
        assert_eq!(line, "ERR limit\n");

        // Also works if a 5th client writes CREATE before reading.
        let mut extra2 = UnixStream::connect(broker.path()).unwrap();
        extra2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(send_and_read(&mut extra2, "CREATE keyboard dev-5\n"), "ERR limit\n");

        // Closing one client frees its slot and destroys its device.
        drop(clients.pop());
        assert!(wait_until(Duration::from_secs(2), || {
            state.lock().unwrap().devices[MAX_DEVICES - 1].destroyed
        }));

        let mut replacement = UnixStream::connect(broker.path()).unwrap();
        replacement.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(send_and_read(&mut replacement, "CREATE keyboard dev-new\n"), "OK\n");

        drop((clients, replacement));
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_malformed_lines_invalid_names_and_overlong_lines() {
        let dir = temp_dir("malformed");
        let (backend, state) = MockBackend::new();
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), "dev.example.bad", backend).unwrap();

        let mut c = UnixStream::connect(broker.path()).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        assert!(send_and_read(&mut c, "\n").starts_with("ERR "));
        assert!(send_and_read(&mut c, "BOGUS\n").starts_with("ERR "));
        assert!(send_and_read(&mut c, "CREATE\n").starts_with("ERR "));
        assert!(send_and_read(&mut c, "CREATE keyboard\n").starts_with("ERR "));
        assert!(send_and_read(&mut c, "CREATE unknown MyDev\n").starts_with("ERR invalid kind"));
        assert!(send_and_read(&mut c, "CREATE keyboard    \n").starts_with("ERR "));
        assert!(send_and_read(&mut c, &format!("CREATE keyboard {}\n", "a".repeat(65))).starts_with("ERR "));
        assert!(send_and_read(&mut c, "CREATE keyboard bad\x07name\n").starts_with("ERR "));
        assert!(send_and_read(&mut c, "CREATE keyboard bad\tname\n").starts_with("ERR "));
        assert!(send_and_read(&mut c, "CREATE keyboard bad\x1bname\n").starts_with("ERR "));
        // Non-ASCII byte rejected.
        c.write_all(b"CREATE keyboard \xff\n").unwrap();
        let mut resp = String::new();
        io::BufReader::new(c.try_clone().unwrap()).read_line(&mut resp).unwrap();
        assert!(resp.starts_with("ERR "), "got {resp:?}");

        // Malformed EV lines are dropped silently without breaking the session.
        c.write_all(b"EV\nEV 1\nEV 1 30\nEV 1 30 1 2\nEV x y z\n").unwrap();
        assert_eq!(send_and_read(&mut c, "PING\n"), "PONG\n");

        // Valid 64-byte name succeeds.
        assert_eq!(send_and_read(&mut c, &format!("CREATE keyboard {}\n", "x".repeat(64))), "OK\n");

        // Backend creation failure reports ERR cleanly.
        state.lock().unwrap().fail_create = Some("uinput unavailable\nnextline".into());
        let mut c2 = UnixStream::connect(broker.path()).unwrap();
        c2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let err = send_and_read(&mut c2, "CREATE keyboard k2\n");
        assert_eq!(err, "ERR uinput unavailable nextline\n");

        // Line exceeding MAX_LINE_BYTES (512) returns ERR line too long and disconnects, destroying the device!
        let overlong = format!("{}\n", "A".repeat(MAX_LINE_BYTES + 10));
        let _ = c.write_all(overlong.as_bytes());
        let mut err_line = String::new();
        io::BufReader::new(&mut c).read_line(&mut err_line).unwrap();
        assert_eq!(err_line, "ERR line too long\n");
        assert!(wait_until(Duration::from_secs(2), || state.lock().unwrap().devices[0].destroyed));

        drop((c, c2));
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn broker_drop_immediately_destroys_devices_and_closes_active_clients() {
        let dir = temp_dir("drop");
        let (backend, state) = MockBackend::new();
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), "dev.example.drop", backend).unwrap();
        let sock_path = broker.path().to_owned();

        let mut c1 = UnixStream::connect(&sock_path).unwrap();
        let mut c2 = UnixStream::connect(&sock_path).unwrap();
        c1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        c2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(send_and_read(&mut c1, "CREATE keyboard k1\n"), "OK\n");
        assert_eq!(send_and_read(&mut c2, "CREATE gamepad g1\n"), "OK\n");

        // Drop broker while both clients are STILL connected and holding devices!
        drop(broker);

        // Devices MUST be destroyed synchronously before drop() returned, and socket unlinked.
        assert!(!sock_path.exists(), "socket must be unlinked on drop");
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.devices.len(), 2);
            assert!(guard.devices[0].destroyed, "device 0 must be destroyed immediately on broker drop");
            assert!(guard.devices[1].destroyed, "device 1 must be destroyed immediately on broker drop");
        }

        // Clients see EOF/error immediately.
        let mut buf = [0u8; 16];
        let res = c1.read(&mut buf);
        assert!(matches!(res, Ok(0) | Err(_)), "client should see closed socket after broker drop, got {res:?}");
        drop((c1, c2));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pipelined_events_destroy_recreate_and_exact_line_limit() {
        let dir = temp_dir("pipe");
        let (backend, state) = MockBackend::new();
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), "dev.example.pipe", backend).unwrap();
        let mut c = UnixStream::connect(broker.path()).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        // Pipeline CREATE + EV + PING in a single write, including CRLF.
        c.write_all(b"CREATE keyboard pipe-kbd\r\nEV 1 30 1\nEV 0 0 0\nEV 1 30 0\nEV 0 0 0\nPING\r\n").unwrap();
        let mut reader = io::BufReader::new(c.try_clone().unwrap());
        let mut l1 = String::new();
        let mut l2 = String::new();
        reader.read_line(&mut l1).unwrap();
        reader.read_line(&mut l2).unwrap();
        assert_eq!(l1, "OK\n");
        assert_eq!(l2, "PONG\n");

        // DESTROY then recreate as gamepad on the same connection.
        assert_eq!(send_and_read(&mut c, "DESTROY\n"), "OK\n");
        assert_eq!(send_and_read(&mut c, "CREATE gamepad pipe-pad\n"), "OK\n");
        c.write_all(b"EV 1 304 1\nEV 0 0 0\n").unwrap();
        assert_eq!(send_and_read(&mut c, "PING\n"), "PONG\n");

        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.devices.len(), 2);
            assert!(guard.devices[0].destroyed);
            assert_eq!(guard.devices[0].events, vec![(EV_KEY, 30, 1), (EV_SYN, 0, 0), (EV_KEY, 30, 0), (EV_SYN, 0, 0)]);
            assert!(!guard.devices[1].destroyed);
            assert_eq!(guard.devices[1].events, vec![(EV_KEY, 304, 1), (EV_SYN, 0, 0)]);
        }

        // Exact 512-byte line (including '\n') returns ERR unknown command (not line too long);
        // 513-byte line returns ERR line too long and disconnects.
        let exact = format!("{}\n", "X".repeat(MAX_LINE_BYTES - 1));
        assert_eq!(exact.len(), MAX_LINE_BYTES);
        assert_eq!(send_and_read(&mut c, &exact), "ERR unknown command\n");

        let too_long = format!("{}\n", "X".repeat(MAX_LINE_BYTES));
        assert_eq!(too_long.len(), MAX_LINE_BYTES + 1);
        assert_eq!(send_and_read(&mut c, &too_long), "ERR line too long\n");
        assert!(wait_until(Duration::from_secs(2), || state.lock().unwrap().devices[1].destroyed));

        drop((reader, c));
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blocks_console_shortcut_chords_across_devices_while_allowing_standalone_keys() {
        let dir = temp_dir("cad");
        let (backend, state) = MockBackend::new();
        let broker = UinputBroker::start_with_backend(&dir, current_uid(), "dev.example.cad", backend).unwrap();

        let mut k1 = UnixStream::connect(broker.path()).unwrap();
        let mut k2 = UnixStream::connect(broker.path()).unwrap();
        k1.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        k2.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(send_and_read(&mut k1, "CREATE keyboard kbd-1\n"), "OK\n");
        assert_eq!(send_and_read(&mut k2, "CREATE combo kbd-2\n"), "OK\n");

        // Single-device Ctrl+Alt+Delete, Ctrl+Alt+KPDot, and Alt+F2 must all be dropped.
        k1.write_all(
            format!(
                "EV 1 {KEY_LEFTCTRL} 1\nEV 1 {KEY_LEFTALT} 1\n\
                 EV 1 {KEY_DELETE} 1\nEV 1 {KEY_KPDOT} 1\nEV 1 60 1\n\
                 EV 0 0 0\n"
            )
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(send_and_read(&mut k1, "PING\n"), "PONG\n");

        // Cross-device bypass: k1 still holds Ctrl+Alt while k2 tries Delete, KPDot, and F2.
        k2.write_all(format!("EV 1 {KEY_DELETE} 1\nEV 1 {KEY_KPDOT} 1\nEV 1 60 1\nEV 0 0 0\n").as_bytes()).unwrap();
        assert_eq!(send_and_read(&mut k2, "PING\n"), "PONG\n");

        {
            let guard = state.lock().unwrap();
            assert!(!guard.devices[0].events.iter().any(|&(t, c, v)| t == EV_KEY && v != 0 && matches!(c, KEY_DELETE | KEY_KPDOT | 60)));
            assert!(!guard.devices[1].events.iter().any(|&(t, c, v)| t == EV_KEY && v != 0 && matches!(c, KEY_DELETE | KEY_KPDOT | 60)));
        }

        // Disconnect k1 (clearing its held Ctrl+Alt). Now standalone Delete and F2 on k2 are allowed,
        // while reverse-order Delete + Ctrl + Alt drops the completing Alt!
        drop(k1);
        assert!(wait_until(Duration::from_secs(2), || {
            state.lock().unwrap().devices[0].destroyed
                && broker.shared.state.lock().unwrap().conns.len() == 1
        }));

        k2.write_all(
            format!(
                "EV 1 {KEY_DELETE} 1\nEV 1 {KEY_LEFTCTRL} 1\nEV 1 {KEY_LEFTALT} 1\n\
                 EV 1 {KEY_DELETE} 0\nEV 1 {KEY_LEFTCTRL} 0\nEV 1 60 1\nEV 1 60 0\nEV 0 0 0\n"
            )
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(send_and_read(&mut k2, "PING\n"), "PONG\n");

        {
            let guard = state.lock().unwrap();
            let k2_ev = &guard.devices[1].events;
            assert!(k2_ev.contains(&(EV_KEY, KEY_DELETE, 1)), "standalone KEY_DELETE must be allowed");
            assert!(k2_ev.contains(&(EV_KEY, 60, 1)), "standalone KEY_F2 must be allowed");
            assert!(!k2_ev.contains(&(EV_KEY, KEY_LEFTALT, 1)), "completing Alt while Ctrl+Delete held must be blocked");
        }

        drop(k2);
        drop(broker);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn forbidden_keys_cover_all_system_reserved_codes() {
        let required = [
            KEY_SCROLLLOCK, KEY_POWER, KEY_SLEEP, KEY_SUSPEND, KEY_WAKEUP,
            KEY_VOLUMEUP, KEY_VOLUMEDOWN, KEY_MUTE, BTN_MODE,
            KEY_SYSRQ, KEY_RFKILL, KEY_BRIGHTNESSDOWN, KEY_BRIGHTNESSUP,
            KEY_RESTART, KEY_SCREENLOCK, KEY_PLAYPAUSE, KEY_NEXTSONG, KEY_PREVIOUSSONG,
        ];
        for code in required {
            assert!(is_forbidden_key(code), "code {code} must be forbidden");
            for kind in [DeviceKind::Keyboard, DeviceKind::Mouse, DeviceKind::Combo, DeviceKind::Gamepad] {
                assert!(!kind.allows_key(code), "{kind:?} must reject forbidden code {code}");
                assert!(!kind.allows_event(EV_KEY, code, 1), "{kind:?} must reject EV_KEY for {code}");
                assert!(!kind.allowed_keys().contains(&code), "{kind:?} must not register {code}");
            }
        }
    }

    struct MockVtState {
        active_vt: u16,
        mode: i64,
        transitions: Vec<(u16, i64)>,
    }

    struct MockVtOps {
        state: Arc<Mutex<MockVtState>>,
    }

    impl MockVtOps {
        fn new(active_vt: u16, initial_mode: i64) -> (Arc<Self>, Arc<Mutex<MockVtState>>) {
            let state = Arc::new(Mutex::new(MockVtState {
                active_vt,
                mode: initial_mode,
                transitions: Vec::new(),
            }));
            (Arc::new(Self { state: Arc::clone(&state) }), state)
        }
    }

    impl VtKbdOps for MockVtOps {
        fn get_active_mode(&self) -> Option<(u16, i64)> {
            let s = self.state.lock().unwrap();
            Some((s.active_vt, s.mode))
        }

        fn set_mode(&self, vt: u16, mode: i64) -> bool {
            let mut s = self.state.lock().unwrap();
            s.mode = mode;
            s.transitions.push((vt, mode));
            true
        }
    }

    #[test]
    fn overlapping_brokers_keep_vt_k_off_until_last_virtual_keyboard_exits() {
        const K_UNICODE: i64 = 3;
        let dir = temp_dir("vt-overlap");
        let (backend_a, _) = MockBackend::new();
        let (backend_b, _) = MockBackend::new();
        let (vt_ops, vt_state) = MockVtOps::new(1, K_UNICODE);

        // Two overlapping brokers (e.g. nested `gizlet run`) sharing the same socket dir.
        let broker_a = UinputBroker::start_with_backends(
            &dir,
            current_uid(),
            "dev.example.outer",
            backend_a,
            Arc::clone(&vt_ops) as Arc<dyn VtKbdOps>,
        )
        .unwrap();
        let broker_b = UinputBroker::start_with_backends(
            &dir,
            current_uid(),
            "dev.example.inner",
            backend_b,
            Arc::clone(&vt_ops) as Arc<dyn VtKbdOps>,
        )
        .unwrap();

        // Gamepad alone does not touch VT keyboard mode.
        let mut pad_a = UnixStream::connect(broker_a.path()).unwrap();
        pad_a.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(send_and_read(&mut pad_a, "CREATE gamepad pad-a\n"), "OK\n");
        assert_eq!(vt_state.lock().unwrap().mode, K_UNICODE);

        // Broker A creates a keyboard -> VT enters K_OFF.
        let mut kbd_a = UnixStream::connect(broker_a.path()).unwrap();
        kbd_a.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(send_and_read(&mut kbd_a, "CREATE keyboard kbd-a\n"), "OK\n");
        assert_eq!(vt_state.lock().unwrap().mode, K_OFF);

        // Broker B creates a combo device while A's keyboard is active -> joins shared lease.
        let mut kbd_b = UnixStream::connect(broker_b.path()).unwrap();
        kbd_b.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        assert_eq!(send_and_read(&mut kbd_b, "CREATE combo kbd-b\n"), "OK\n");
        assert_eq!(vt_state.lock().unwrap().mode, K_OFF);

        // Broker A destroys its keyboard AND exits while Broker B's keyboard is still live:
        // VT MUST stay K_OFF!
        assert_eq!(send_and_read(&mut kbd_a, "DESTROY\n"), "OK\n");
        drop((kbd_a, pad_a, broker_a));
        assert_eq!(
            vt_state.lock().unwrap().mode,
            K_OFF,
            "VT must remain K_OFF while Broker B still has an active virtual keyboard"
        );

        // Once Broker B destroys its keyboard (the last virtual keyboard across all brokers),
        // VT keyboard mode is restored to K_UNICODE!
        assert_eq!(send_and_read(&mut kbd_b, "DESTROY\n"), "OK\n");
        assert_eq!(
            vt_state.lock().unwrap().mode,
            K_UNICODE,
            "VT mode must be restored once the last virtual keyboard is destroyed"
        );
        assert_eq!(vt_state.lock().unwrap().transitions, vec![(1, K_OFF), (1, K_UNICODE)]);

        // Re-creating on Broker B re-acquires K_OFF, and dropping Broker B restores K_UNICODE.
        assert_eq!(send_and_read(&mut kbd_b, "CREATE keyboard kbd-b2\n"), "OK\n");
        assert_eq!(vt_state.lock().unwrap().mode, K_OFF);
        drop(broker_b);
        assert_eq!(vt_state.lock().unwrap().mode, K_UNICODE);

        drop(kbd_b);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn broker_device_id_distinguishes_broker_from_bt_remote() {
        assert!(is_broker_device_id(BUS_VIRTUAL, BROKER_VENDOR_ID, BROKER_PRODUCT_ID));
        // bt_remote/uhid.rs uses BUS_VIRTUAL + 0x1d6b:0x0104 and must NOT be treated as a broker device.
        assert!(!is_broker_device_id(BUS_VIRTUAL, 0x1d6b, 0x0104));
        assert!(!is_broker_device_id(0x03, BROKER_VENDOR_ID, BROKER_PRODUCT_ID));
    }
}
