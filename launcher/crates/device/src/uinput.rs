//! The kernel's `/dev/uinput` interface (`linux/uinput.h`): what the virtual gamepads of `inputd` and
//! the devices of the apps' uinput broker are made with.

use std::fs::OpenOptions;
use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;
const UINPUT_BASE: u8 = b'U';

const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)) as libc::c_ulong
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InputId {
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UinputSetup {
    pub id: InputId,
    pub name: [libc::c_char; 80],
    pub ff_effects_max: u32,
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
pub struct UinputFfUpload {
    pub request_id: u32,
    pub retval: i32,
    pub effect: libc::ff_effect,
    pub old: libc::ff_effect,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UinputFfErase {
    pub request_id: u32,
    pub retval: i32,
    pub effect_id: u32,
}

const _: () = assert!(std::mem::size_of::<InputId>() == 8);
const _: () = assert!(std::mem::size_of::<UinputSetup>() == 92);
const _: () = assert!(std::mem::size_of::<InputAbsinfo>() == 24);
const _: () = assert!(std::mem::size_of::<UinputAbsSetup>() == 28);
const _: () = assert!(std::mem::size_of::<UinputFfErase>() == 12);

pub const UI_DEV_CREATE: libc::c_ulong = ioc(IOC_NONE, UINPUT_BASE, 1, 0);
pub const UI_DEV_DESTROY: libc::c_ulong = ioc(IOC_NONE, UINPUT_BASE, 2, 0);
pub const UI_DEV_SETUP: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 3, std::mem::size_of::<UinputSetup>());
const UI_ABS_SETUP: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 4, std::mem::size_of::<UinputAbsSetup>());
pub const UI_SET_EVBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 100, std::mem::size_of::<libc::c_int>());
pub const UI_SET_KEYBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 101, std::mem::size_of::<libc::c_int>());
pub const UI_SET_RELBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 102, std::mem::size_of::<libc::c_int>());
const UI_SET_ABSBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 103, std::mem::size_of::<libc::c_int>());
pub const UI_SET_FFBIT: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 107, std::mem::size_of::<libc::c_int>());
pub const UI_SET_PHYS: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 108, std::mem::size_of::<*const libc::c_char>());
pub const UI_BEGIN_FF_UPLOAD: libc::c_ulong = ioc(IOC_READ | IOC_WRITE, UINPUT_BASE, 200, std::mem::size_of::<UinputFfUpload>());
pub const UI_END_FF_UPLOAD: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 201, std::mem::size_of::<UinputFfUpload>());
pub const UI_BEGIN_FF_ERASE: libc::c_ulong = ioc(IOC_READ | IOC_WRITE, UINPUT_BASE, 202, std::mem::size_of::<UinputFfErase>());
pub const UI_END_FF_ERASE: libc::c_ulong = ioc(IOC_WRITE, UINPUT_BASE, 203, std::mem::size_of::<UinputFfErase>());

/// Opens `/dev/uinput` without blocking; programs started later do not inherit it.
pub fn open() -> io::Result<OwnedFd> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/uinput")?;
    Ok(file.into())
}

pub fn ioctl_int(fd: RawFd, req: libc::c_ulong, val: libc::c_int) -> io::Result<()> {
    if unsafe { libc::ioctl(fd, req as _, val) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Gives the device being made the absolute axis `code`.
pub fn set_abs(fd: RawFd, (code, minimum, maximum, fuzz, flat): (u16, i32, i32, i32, i32)) -> io::Result<()> {
    ioctl_int(fd, UI_SET_ABSBIT, libc::c_int::from(code))?;
    let setup = UinputAbsSetup { code, absinfo: InputAbsinfo { value: 0, minimum, maximum, fuzz, flat, resolution: 0 } };
    if unsafe { libc::ioctl(fd, UI_ABS_SETUP as _, &setup as *const UinputAbsSetup) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Writes all of `events`, however often the write is cut short.
pub fn write_events(fd: RawFd, events: &[libc::input_event]) -> io::Result<()> {
    let bytes = unsafe { std::slice::from_raw_parts(events.as_ptr().cast::<u8>(), std::mem::size_of_val(events)) };
    let mut written = 0;
    while written < bytes.len() {
        let n = unsafe { libc::write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written) };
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
