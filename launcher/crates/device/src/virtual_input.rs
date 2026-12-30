//! The identity of the virtual input devices apps make through their uinput broker, so that what
//! listens for the handheld's own buttons (`confirm`, `supervise`, `sysui`, `inputd`) ignores them.

/// The `input_id` of those devices.
pub const BUS_VIRTUAL: u16 = 0x06;
pub const BROKER_VENDOR_ID: u16 = 0x475a; // "GZ"
pub const BROKER_PRODUCT_ID: u16 = 0x5549; // "UI"
pub const BROKER_VERSION: u16 = 1;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_device_id_distinguishes_broker_from_bt_remote() {
        assert!(is_broker_device_id(BUS_VIRTUAL, BROKER_VENDOR_ID, BROKER_PRODUCT_ID));
        // bt_remote/uhid.rs uses BUS_VIRTUAL + 0x1d6b:0x0104 and must NOT be treated as a broker device.
        assert!(!is_broker_device_id(BUS_VIRTUAL, 0x1d6b, 0x0104));
        assert!(!is_broker_device_id(0x03, BROKER_VENDOR_ID, BROKER_PRODUCT_ID));
    }
}
