//! Linux `/dev/uinput` canonical Xbox 360 virtual gamepad emitter (`gizlet-vpad/slot<N>`),
//! including bidirectional `EV_FF` (`UI_FF_UPLOAD` / `UI_FF_ERASE` / `FF_RUMBLE`) forwarding.

/// Canonical virtual gamepad identity (universal Xbox 360 contract).
pub const VPAD_NAME: &str = "Microsoft X-Box 360 pad";
pub const VPAD_PHYS_PREFIX: &str = "gizlet-vpad/";
pub const VPAD_BUS: u16 = 0x0003; // BUS_USB
pub const VPAD_VENDOR: u16 = 0x045e;
pub const VPAD_PRODUCT: u16 = 0x028e;
pub const VPAD_VERSION: u16 = 0x0110;

pub fn slot_phys(slot: u8) -> String {
    format!("{VPAD_PHYS_PREFIX}slot{slot}")
}

/// Rumble command received from an application writing `EV_FF` to a virtual gamepad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RumbleAction {
    Play { strong: u16, weak: u16, duration_ms: u16 },
    Stop,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::normalize::{
        CanonicalState, ABS_HAT0X, ABS_HAT0Y, ABS_RX, ABS_RY, ABS_RZ, ABS_X, ABS_Y, ABS_Z,
        BTN_EAST, BTN_MODE, BTN_NORTH, BTN_SELECT, BTN_SOUTH, BTN_START, BTN_THUMBL, BTN_THUMBR,
        BTN_TL, BTN_TR, BTN_WEST, EV_ABS, EV_KEY,
    };
    use super::*;
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;

    const IOC_NONE: u32 = 0;
    const IOC_WRITE: u32 = 1;
    const IOC_READ: u32 = 2;
    const UINPUT_BASE: u8 = b'U';

    const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
        ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
    }

    const EV_SYN: u16 = 0x00;
    const EV_FF: u16 = 0x15;
    const EV_UINPUT: u16 = 0x0101;
    const SYN_REPORT: u16 = 0x00;
    const FF_RUMBLE: u16 = 0x50;
    const UI_FF_UPLOAD: u16 = 1;
    const UI_FF_ERASE: u16 = 2;
    const FF_EFFECTS_MAX: u32 = 16;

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

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UinputFfUpload {
        request_id: u32,
        retval: i32,
        effect: libc::ff_effect,
        old: libc::ff_effect,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UinputFfErase {
        request_id: u32,
        retval: i32,
        effect_id: u32,
    }

    const _: () = assert!(std::mem::size_of::<InputId>() == 8);
    const _: () = assert!(std::mem::size_of::<UinputSetup>() == 92);
    const _: () = assert!(std::mem::size_of::<InputAbsinfo>() == 24);
    const _: () = assert!(std::mem::size_of::<UinputAbsSetup>() == 28);
    const _: () = assert!(std::mem::size_of::<UinputFfErase>() == 12);

    const UI_DEV_CREATE: libc::c_ulong = ioc(IOC_NONE, UINPUT_BASE, 1, 0);
    const UI_DEV_DESTROY: libc::c_ulong = ioc(IOC_NONE, UINPUT_BASE, 2, 0);
    const UI_DEV_SETUP: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 3, std::mem::size_of::<UinputSetup>());
    const UI_ABS_SETUP: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 4, std::mem::size_of::<UinputAbsSetup>());
    const UI_SET_EVBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 100, std::mem::size_of::<libc::c_int>());
    const UI_SET_KEYBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 101, std::mem::size_of::<libc::c_int>());
    const UI_SET_ABSBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 103, std::mem::size_of::<libc::c_int>());
    const UI_SET_FFBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 107, std::mem::size_of::<libc::c_int>());
    const UI_SET_PHYS: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 108, std::mem::size_of::<*const libc::c_char>());
    const UI_BEGIN_FF_UPLOAD: libc::c_ulong = ioc(IOC_READ | IOC_WRITE, UINPUT_BASE, 200, std::mem::size_of::<UinputFfUpload>());
    const UI_END_FF_UPLOAD: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 201, std::mem::size_of::<UinputFfUpload>());
    const UI_BEGIN_FF_ERASE: libc::c_ulong = ioc(IOC_READ | IOC_WRITE, UINPUT_BASE, 202, std::mem::size_of::<UinputFfErase>());
    const UI_END_FF_ERASE: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 203, std::mem::size_of::<UinputFfErase>());

    fn ioctl_int(fd: libc::c_int, req: libc::c_ulong, val: libc::c_int) -> io::Result<()> {
        if unsafe { libc::ioctl(fd, req as _, val) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    #[derive(Clone, Copy, Debug)]
    struct StoredRumble {
        strong: u16,
        weak: u16,
        duration_ms: u16,
    }

    /// One live canonical virtual gamepad node exposed via `/dev/uinput`.
    pub struct VirtualGamepad {
        pub slot: u8,
        fd: OwnedFd,
        last: CanonicalState,
        effects: HashMap<u16, StoredRumble>,
    }

    impl VirtualGamepad {
        pub fn create(slot: u8) -> io::Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open("/dev/uinput")?;
            let fd: OwnedFd = file.into();
            let raw = fd.as_raw_fd();

            let phys = CString::new(slot_phys(slot))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            if unsafe { libc::ioctl(raw, UI_SET_PHYS as _, phys.as_ptr()) } < 0 {
                return Err(io::Error::last_os_error());
            }

            ioctl_int(raw, UI_SET_EVBIT, EV_KEY as libc::c_int)?;
            ioctl_int(raw, UI_SET_EVBIT, EV_ABS as libc::c_int)?;
            ioctl_int(raw, UI_SET_EVBIT, EV_FF as libc::c_int)?;

            // Exact 11-button Xbox 360 layout (b0..b10).
            for key in [
                BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START,
                BTN_MODE, BTN_THUMBL, BTN_THUMBR,
            ] {
                ioctl_int(raw, UI_SET_KEYBIT, key as libc::c_int)?;
            }

            // Exact 6 axes + Hat0X/Y Xbox 360 layout.
            let axes: [(u16, i32, i32, i32, i32); 8] = [
                (ABS_X, -32768, 32767, 16, 128),
                (ABS_Y, -32768, 32767, 16, 128),
                (ABS_Z, 0, 255, 0, 0),
                (ABS_RX, -32768, 32767, 16, 128),
                (ABS_RY, -32768, 32767, 16, 128),
                (ABS_RZ, 0, 255, 0, 0),
                (ABS_HAT0X, -1, 1, 0, 0),
                (ABS_HAT0Y, -1, 1, 0, 0),
            ];
            for (code, minimum, maximum, fuzz, flat) in axes {
                ioctl_int(raw, UI_SET_ABSBIT, code as libc::c_int)?;
                let setup = UinputAbsSetup {
                    code,
                    absinfo: InputAbsinfo { value: 0, minimum, maximum, fuzz, flat, resolution: 0 },
                };
                if unsafe { libc::ioctl(raw, UI_ABS_SETUP as _, &setup) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }

            ioctl_int(raw, UI_SET_FFBIT, FF_RUMBLE as libc::c_int)?;

            let mut setup = UinputSetup {
                id: InputId {
                    bustype: VPAD_BUS,
                    vendor: VPAD_VENDOR,
                    product: VPAD_PRODUCT,
                    version: VPAD_VERSION,
                },
                name: [0; 80],
                ff_effects_max: FF_EFFECTS_MAX,
            };
            for (dst, &b) in setup.name.iter_mut().zip(VPAD_NAME.as_bytes()) {
                *dst = b as libc::c_char;
            }
            if unsafe { libc::ioctl(raw, UI_DEV_SETUP as _, &setup) } < 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { libc::ioctl(raw, UI_DEV_CREATE as _) } < 0 {
                return Err(io::Error::last_os_error());
            }

            Ok(Self { slot, fd, last: CanonicalState::default(), effects: HashMap::new() })
        }

        pub fn raw_fd(&self) -> libc::c_int {
            self.fd.as_raw_fd()
        }

        /// Writes only changed keys/axes since the previous state plus one `SYN_REPORT`.
        pub fn sync_state(&mut self, next: &CanonicalState) -> io::Result<()> {
            if *next == self.last {
                return Ok(());
            }
            let mut events: Vec<libc::input_event> = Vec::with_capacity(20);
            let push = |ev: &mut Vec<libc::input_event>, ty: u16, code: u16, val: i32| {
                let mut e: libc::input_event = unsafe { std::mem::zeroed() };
                e.type_ = ty;
                e.code = code;
                e.value = val;
                ev.push(e);
            };

            let prev = self.last;
            // Real Linux `xpad` Xbox 360 (`045e:028e`) wire convention:
            //   BTN_SOUTH (0x130, b0) = physical South (Xbox A)
            //   BTN_EAST  (0x131, b1) = physical East  (Xbox B)
            //   BTN_NORTH (0x133 = BTN_X, b2) = physical West  (Xbox X)
            //   BTN_WEST  (0x134 = BTN_Y, b3) = physical North (Xbox Y)
            let key_diffs: [(u16, bool, bool); 11] = [
                (BTN_SOUTH, prev.south, next.south),
                (BTN_EAST, prev.east, next.east),
                (BTN_NORTH, prev.west, next.west),
                (BTN_WEST, prev.north, next.north),
                (BTN_TL, prev.l1, next.l1),
                (BTN_TR, prev.r1, next.r1),
                (BTN_SELECT, prev.select, next.select),
                (BTN_START, prev.start, next.start),
                (BTN_MODE, prev.mode, next.mode),
                (BTN_THUMBL, prev.l3, next.l3),
                (BTN_THUMBR, prev.r3, next.r3),
            ];
            for (code, old, new) in key_diffs {
                if old != new {
                    push(&mut events, EV_KEY, code, i32::from(new));
                }
            }

            let abs_diffs: [(u16, i32, i32); 8] = [
                (ABS_X, i32::from(prev.lx), i32::from(next.lx)),
                (ABS_Y, i32::from(prev.ly), i32::from(next.ly)),
                (ABS_Z, i32::from(prev.lt), i32::from(next.lt)),
                (ABS_RX, i32::from(prev.rx), i32::from(next.rx)),
                (ABS_RY, i32::from(prev.ry), i32::from(next.ry)),
                (ABS_RZ, i32::from(prev.rt), i32::from(next.rt)),
                (ABS_HAT0X, i32::from(prev.hat_x), i32::from(next.hat_x)),
                (ABS_HAT0Y, i32::from(prev.hat_y), i32::from(next.hat_y)),
            ];
            for (code, old, new) in abs_diffs {
                if old != new {
                    push(&mut events, EV_ABS, code, new);
                }
            }

            if events.is_empty() {
                self.last = *next;
                return Ok(());
            }
            push(&mut events, EV_SYN, SYN_REPORT, 0);
            self.write_events(&events)?;
            self.last = *next;
            Ok(())
        }

        /// Pulses `BTN_MODE` (Home) press + release for an extended-key `QuickMenu` binding.
        pub fn pulse_mode(&mut self) -> io::Result<()> {
            let mut down = self.last;
            down.mode = true;
            self.sync_state(&down)?;
            let mut up = down;
            up.mode = false;
            self.sync_state(&up)
        }

        fn write_events(&self, events: &[libc::input_event]) -> io::Result<()> {
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    events.as_ptr().cast::<u8>(),
                    std::mem::size_of_val(events),
                )
            };
            let mut off = 0;
            while off < bytes.len() {
                let n = unsafe {
                    libc::write(
                        self.fd.as_raw_fd(),
                        bytes[off..].as_ptr().cast(),
                        bytes.len() - off,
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
                off += n as usize;
            }
            Ok(())
        }

        /// Drains pending `EV_UINPUT` (`UI_FF_UPLOAD`/`UI_FF_ERASE`) and `EV_FF` play/stop
        /// requests from the kernel and returns any rumble actions to forward to physical motors.
        pub fn drain_ff(&mut self) -> Vec<RumbleAction> {
            let mut actions = Vec::new();
            let mut buf: [libc::input_event; 16] = unsafe { std::mem::zeroed() };
            let raw = self.fd.as_raw_fd();
            loop {
                let n = unsafe {
                    libc::read(raw, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf))
                };
                if n <= 0 {
                    break;
                }
                let count = n as usize / std::mem::size_of::<libc::input_event>();
                for ev in &buf[..count] {
                    match ev.type_ {
                        EV_UINPUT if ev.code == UI_FF_UPLOAD => {
                            let mut up: UinputFfUpload = unsafe { std::mem::zeroed() };
                            up.request_id = ev.value as u32;
                            if unsafe { libc::ioctl(raw, UI_BEGIN_FF_UPLOAD as _, &mut up) } == 0 {
                                up.retval = 0;
                                if up.effect.type_ == FF_RUMBLE {
                                    let rumble = unsafe {
                                        std::ptr::read_unaligned(
                                            up.effect.u.as_ptr().cast::<libc::ff_rumble_effect>(),
                                        )
                                    };
                                    self.effects.insert(
                                        up.effect.id as u16,
                                        StoredRumble {
                                            strong: rumble.strong_magnitude,
                                            weak: rumble.weak_magnitude,
                                            duration_ms: up.effect.replay.length,
                                        },
                                    );
                                }
                                unsafe { libc::ioctl(raw, UI_END_FF_UPLOAD as _, &mut up) };
                            }
                        }
                        EV_UINPUT if ev.code == UI_FF_ERASE => {
                            let mut er: UinputFfErase = unsafe { std::mem::zeroed() };
                            er.request_id = ev.value as u32;
                            if unsafe { libc::ioctl(raw, UI_BEGIN_FF_ERASE as _, &mut er) } == 0 {
                                er.retval = 0;
                                self.effects.remove(&(er.effect_id as u16));
                                unsafe { libc::ioctl(raw, UI_END_FF_ERASE as _, &mut er) };
                            }
                        }
                        EV_FF => {
                            if ev.value > 0 {
                                if let Some(eff) = self.effects.get(&ev.code) {
                                    actions.push(RumbleAction::Play {
                                        strong: eff.strong,
                                        weak: eff.weak,
                                        duration_ms: eff.duration_ms.max(40),
                                    });
                                }
                            } else {
                                actions.push(RumbleAction::Stop);
                            }
                        }
                        _ => {}
                    }
                }
            }
            actions
        }
    }

    impl Drop for VirtualGamepad {
        fn drop(&mut self) {
            unsafe {
                libc::ioctl(self.fd.as_raw_fd(), UI_DEV_DESTROY as _);
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::VirtualGamepad;
