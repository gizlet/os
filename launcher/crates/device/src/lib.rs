//! The handheld's hardware: sound, display, input, radios and power. What a board has comes from its
//! device tree and sysfs, never from its model name.

gizlet_base::same_target!();

pub mod audio_tuning;
pub mod audio_volume;
#[cfg(unix)]
pub mod awake;
pub mod backlight;
pub mod bluetooth;
pub mod cast_status;
pub mod device_levels;
pub mod drm;
pub mod drm_capture;
pub mod drm_reset;
pub mod fn_debounce;
pub mod freq;
pub mod gpu_driver;
pub mod input_resolve;
pub mod lan;
pub mod mixer;
pub mod osd;
pub mod osd_mirror;
pub mod pipewire;
pub mod rgb_leds;
#[cfg(target_os = "linux")]
pub mod uinput;
pub mod usb;
pub mod usb_audio;
pub mod virtual_input;
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub mod volume_keys;
pub mod wifi_power_save;
pub mod zram;

/// Abstract Unix datagram socket name shared by `system-ui` and root input daemons
/// (`U`/`D`/`M` volume steps, `P` 0 ms screenshot pre-capture, `S` commit screenshot).
pub const SYS_CMD_SOCKET: &[u8] = b"gizlet-volume-cmd";

/// Fire-and-forget single-byte command to `system-ui` over [`SYS_CMD_SOCKET`] (UID 0 verified).
#[cfg(target_os = "linux")]
pub fn send_sys_cmd(byte: u8) {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};

    let Ok(addr) = SocketAddr::from_abstract_name(SYS_CMD_SOCKET) else {
        return;
    };
    let Ok(sock) = UnixDatagram::unbound() else {
        return;
    };
    let _ = sock.set_nonblocking(true);
    let _ = sock.send_to_addr(&[byte], &addr);
}
