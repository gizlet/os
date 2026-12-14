//! `/dev/uhid` virtual gamepad emitter (`Gizlet Remote`, `BUS_VIRTUAL`).
//!
//! Creates a zero-stick/D-Pad + 15-button virtual gamepad without setting `KEY_A`,
//! so `device-input`, `supervise.rs`, SDL2, and RetroArch treat it cleanly as a
//! controller with disconnect zeroing.

use super::keymap::PhysicalButton;
use std::collections::BTreeSet;
use std::io;

// Linux hid-input maps individual D-pad usages to fixed directions even on
// release. A single nullable hat makes the all-zero idle report unambiguous.
pub const REPORT_DESCRIPTOR: [u8; 49] = [
    0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Generic Desktop · Application (Game Pad)
    0x05, 0x01, 0x09, 0x39, 0x15, 0x01, 0x25, 0x08, // Hat Switch, logical 1..8
    0x75, 0x04, 0x95, 0x01, 0x81, 0x42, // 4 bits Data,Var,Abs,Null State
    0x75, 0x04, 0x95, 0x01, 0x81, 0x03, // 4 bits constant padding
    0x05, 0x09, 0x19, 0x01, 0x29, 0x0F, // Usage Page Button: 1..15 (0x130..0x13e)
    0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x0F, 0x81, 0x02, // 15 bits Data,Var,Abs
    0x75, 0x01, 0x95, 0x01, 0x81, 0x03, // 1 bit constant padding
    0xC0, // End Collection
];

pub const REPORT_BYTES: usize = 3;
const IDLE_REPORT: [u8; REPORT_BYTES] = [0; REPORT_BYTES];

/// Encodes active physical buttons into a 3-byte HID report matching `REPORT_DESCRIPTOR`:
/// - `byte[0]`: low nibble is the hat (0 centered, 1 up through 8 up-left clockwise)
/// - `byte[1..=2]`: Button 1..15 (`BTN_SOUTH`..`BTN_THUMBR`) little-endian bitmask
pub fn encode_report(pressed: &BTreeSet<PhysicalButton>) -> [u8; REPORT_BYTES] {
    let (mut x, mut y) = (0, 0);
    let mut btns = 0u16;
    for &b in pressed {
        match b {
            PhysicalButton::DpadUp => y -= 1,
            PhysicalButton::DpadDown => y += 1,
            PhysicalButton::DpadRight => x += 1,
            PhysicalButton::DpadLeft => x -= 1,
            PhysicalButton::South => btns |= 1 << 0,
            PhysicalButton::East => btns |= 1 << 1,
            PhysicalButton::North => btns |= 1 << 3,
            PhysicalButton::West => btns |= 1 << 4,
            PhysicalButton::Tl => btns |= 1 << 6,
            PhysicalButton::Tr => btns |= 1 << 7,
            PhysicalButton::Tl2 => btns |= 1 << 8,
            PhysicalButton::Tr2 => btns |= 1 << 9,
            PhysicalButton::Select => btns |= 1 << 10,
            PhysicalButton::Start => btns |= 1 << 11,
            PhysicalButton::Mode => btns |= 1 << 12,
            PhysicalButton::ThumbL => btns |= 1 << 13,
            PhysicalButton::ThumbR => btns |= 1 << 14,
        }
    }
    let hat = match (x, y) {
        (0, 0) => 0,
        (0, -1) => 1,
        (1, -1) => 2,
        (1, 0) => 3,
        (1, 1) => 4,
        (0, 1) => 5,
        (-1, 1) => 6,
        (-1, 0) => 7,
        (-1, -1) => 8,
        _ => unreachable!("each direction occurs at most once in the set"),
    };
    let b_le = btns.to_le_bytes();
    [hat, b_le[0], b_le[1]]
}

#[cfg(target_os = "linux")]
const UHID_DESTROY: u32 = 1;
const UHID_CREATE2: u32 = 11;
const UHID_INPUT2: u32 = 12;
const UHID_DATA_MAX: usize = 4096;
const BUS_VIRTUAL: u16 = 0x06;
const UHID_EVENT_BYTES: usize = 4 + 128 + 64 + 64 + 2 + 2 + 4 * 4 + UHID_DATA_MAX; // 4376 == sizeof(struct uhid_event)

/// Serializes `UHID_CREATE2` into an initialized zero-padded `struct uhid_event` buffer
/// without reading uninitialized union padding.
pub fn encode_create2_event() -> [u8; UHID_EVENT_BYTES] {
    let mut buf = [0u8; UHID_EVENT_BYTES];
    buf[0..4].copy_from_slice(&UHID_CREATE2.to_ne_bytes());
    copy_str(&mut buf[4..132], "Gizlet Remote");
    copy_str(&mut buf[132..196], "gizlet-bt-remote/uhid0");
    // uniq: buf[196..260] remains zeroed
    buf[260..262].copy_from_slice(&(REPORT_DESCRIPTOR.len() as u16).to_ne_bytes());
    buf[262..264].copy_from_slice(&BUS_VIRTUAL.to_ne_bytes());
    buf[264..268].copy_from_slice(&0x1d6bu32.to_ne_bytes()); // vendor
    buf[268..272].copy_from_slice(&0x0104u32.to_ne_bytes()); // product
    buf[272..276].copy_from_slice(&1u32.to_ne_bytes()); // version
    // country: buf[276..280] remains zeroed
    buf[280..280 + REPORT_DESCRIPTOR.len()].copy_from_slice(&REPORT_DESCRIPTOR);
    buf
}

/// Serializes `UHID_INPUT2` into an initialized zero-padded `struct uhid_event` buffer
/// so all bytes after `input2.data[..report.len()]` remain explicitly zero.
pub fn encode_input2_event(report: &[u8; REPORT_BYTES]) -> [u8; UHID_EVENT_BYTES] {
    let mut buf = [0u8; UHID_EVENT_BYTES];
    buf[0..4].copy_from_slice(&UHID_INPUT2.to_ne_bytes());
    buf[4..6].copy_from_slice(&(report.len() as u16).to_ne_bytes());
    buf[6..6 + report.len()].copy_from_slice(report);
    buf
}

fn copy_str(dst: &mut [u8], s: &str) {
    let n = s.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::Write;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UhidCreate2Req {
        name: [u8; 128],
        phys: [u8; 64],
        uniq: [u8; 64],
        rd_size: u16,
        bus: u16,
        vendor: u32,
        product: u32,
        version: u32,
        country: u32,
        rd_data: [u8; UHID_DATA_MAX],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UhidInput2Req {
        size: u16,
        data: [u8; UHID_DATA_MAX],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union UhidEventPayload {
        create2: UhidCreate2Req,
        input2: UhidInput2Req,
    }

    #[repr(C)]
    struct UhidEvent {
        kind: u32,
        u: UhidEventPayload,
    }

    // Kernel <linux/uhid.h> exact ABI layout checks (zero implicit padding inside UhidCreate2Req/UhidEvent).
    const _: () = assert!(std::mem::size_of::<UhidCreate2Req>() == 4372);
    const _: () = assert!(std::mem::size_of::<UhidInput2Req>() == 4098);
    const _: () = assert!(std::mem::size_of::<UhidEvent>() == UHID_EVENT_BYTES);

    pub struct UhidGamepad {
        file: File,
        last_report: [u8; REPORT_BYTES],
    }

    impl UhidGamepad {
        pub fn create() -> io::Result<Self> {
            let mut file = OpenOptions::new().read(true).write(true).open("/dev/uhid")?;
            let create_ev = encode_create2_event();
            file.write_all(&create_ev)?;
            // Emit initial all-zero report so evdev listeners immediately see clean idle state.
            let mut dev = Self {
                file,
                last_report: IDLE_REPORT,
            };
            let _ = dev.send_raw(&IDLE_REPORT);
            Ok(dev)
        }

        pub fn send_report(&mut self, pressed: &BTreeSet<PhysicalButton>) -> io::Result<()> {
            let report = encode_report(pressed);
            if report == self.last_report {
                return Ok(());
            }
            self.send_raw(&report)?;
            self.last_report = report;
            Ok(())
        }

        pub fn clear(&mut self) -> io::Result<()> {
            let res = self.send_raw(&IDLE_REPORT);
            self.last_report = IDLE_REPORT;
            res
        }

        fn send_raw(&mut self, report: &[u8; REPORT_BYTES]) -> io::Result<()> {
            let ev = encode_input2_event(report);
            self.file.write_all(&ev)
        }
    }

    impl Drop for UhidGamepad {
        fn drop(&mut self) {
            let _ = self.clear();
            let ev_type = UHID_DESTROY.to_ne_bytes();
            let _ = self.file.write_all(&ev_type);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod fallback_impl {
    use super::*;

    pub struct UhidGamepad {
        pub last_report: [u8; REPORT_BYTES],
    }

    impl UhidGamepad {
        pub fn create() -> io::Result<Self> {
            Ok(Self {
                last_report: IDLE_REPORT,
            })
        }

        pub fn send_report(&mut self, pressed: &BTreeSet<PhysicalButton>) -> io::Result<()> {
            self.last_report = encode_report(pressed);
            Ok(())
        }

        pub fn clear(&mut self) -> io::Result<()> {
            self.last_report = IDLE_REPORT;
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux_impl::UhidGamepad;
#[cfg(not(target_os = "linux"))]
pub use fallback_impl::UhidGamepad;

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies total HID Input item bit count equals `REPORT_BYTES * 8`.
    #[test]
    fn descriptor_bit_count_matches_report_bytes() {
        let mut idx = 0usize;
        let mut rsize = 0usize;
        let mut rcount = 0usize;
        let mut total_bits = 0usize;
        while idx < REPORT_DESCRIPTOR.len() {
            let b = REPORT_DESCRIPTOR[idx];
            idx += 1;
            let size = match b & 0x03 {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 4,
                _ => unreachable!(),
            };
            let val = if size == 1 {
                REPORT_DESCRIPTOR[idx] as usize
            } else if size == 2 {
                u16::from_le_bytes([REPORT_DESCRIPTOR[idx], REPORT_DESCRIPTOR[idx + 1]]) as usize
            } else {
                0
            };
            let item = b & 0xfc;
            match item {
                0x74 => rsize = val,  // Report Size
                0x94 => rcount = val, // Report Count
                0x80 => total_bits += rsize * rcount, // Input
                _ => {}
            }
            idx += size;
        }
        assert_eq!(total_bits, REPORT_BYTES * 8);
    }

    #[test]
    fn descriptor_declares_a_nullable_hat_before_the_buttons() {
        // A zero report must be outside the logical range, including at device creation.
        assert_eq!(
            &REPORT_DESCRIPTOR[6..42],
            &[
                0x05, 0x01, 0x09, 0x39, // Generic Desktop, Hat Switch
                0x15, 1, 0x25, 8, // logical 1..8
                0x75, 4, 0x95, 1, 0x81, 0x42, // one 4-bit absolute input with Null State
                0x75, 4, 0x95, 1, 0x81, 0x03, // pad to the next byte
                0x05, 9, 0x19, 1, 0x29, 15, // buttons 1..15
                0x15, 0, 0x25, 1, // reset logical range to 0..1
                0x75, 1, 0x95, 15, 0x81, 0x02, // fifteen 1-bit inputs
            ]
        );
    }

    #[test]
    fn hat_centers_at_idle_and_on_release_for_every_dpad_combination() {
        use PhysicalButton::*;
        let mut held = BTreeSet::new();
        assert_eq!(IDLE_REPORT, [0, 0, 0]);
        assert_eq!(encode_report(&held), IDLE_REPORT);
        assert_eq!(&encode_input2_event(&IDLE_REPORT)[6..9], &[0, 0, 0]);
        for (keys, hat) in [
            (&[DpadUp][..], 1),
            (&[DpadUp, DpadRight], 2),
            (&[DpadRight], 3),
            (&[DpadDown, DpadRight], 4),
            (&[DpadDown], 5),
            (&[DpadDown, DpadLeft], 6),
            (&[DpadLeft], 7),
            (&[DpadUp, DpadLeft], 8),
            // Opposites cancel only their own axis.
            (&[DpadUp, DpadDown], 0),
            (&[DpadLeft, DpadRight], 0),
            (&[DpadUp, DpadDown, DpadRight], 3),
            (&[DpadUp, DpadDown, DpadLeft], 7),
            (&[DpadLeft, DpadRight, DpadUp], 1),
            (&[DpadLeft, DpadRight, DpadDown], 5),
            (&[DpadUp, DpadDown, DpadLeft, DpadRight], 0),
        ] {
            held.extend(keys);
            assert_eq!(encode_report(&held), [hat, 0, 0], "{held:?}");
            held.clear();
            assert_eq!(encode_report(&held), IDLE_REPORT);
        }
    }

    #[test]
    fn releasing_directions_preserves_button_bits() {
        use PhysicalButton::*;
        let mut held = BTreeSet::from([DpadUp, DpadLeft, East, Mode]);
        assert_eq!(encode_report(&held), [8, 0x02, 0x10]);
        held.remove(&DpadUp);
        assert_eq!(encode_report(&held), [7, 0x02, 0x10]);
        held.remove(&DpadLeft);
        assert_eq!(encode_report(&held), [0, 0x02, 0x10]);
    }

    #[test]
    fn encodes_fully_initialized_uhid_create2_and_input2_buffers() {
        let create = encode_create2_event();
        assert_eq!(create.len(), 4376);
        assert_eq!(&create[..4], &UHID_CREATE2.to_ne_bytes());
        assert!(create[4..].starts_with(b"Gizlet Remote\0"));
        assert_eq!(&create[260..262], &(REPORT_DESCRIPTOR.len() as u16).to_ne_bytes());
        assert_eq!(&create[280..280 + REPORT_DESCRIPTOR.len()], &REPORT_DESCRIPTOR);
        assert!(create[280 + REPORT_DESCRIPTOR.len()..].iter().all(|&b| b == 0));

        let input = encode_input2_event(&[0x01, 0x02, 0x10]);
        assert_eq!(input.len(), 4376);
        assert_eq!(&input[..4], &UHID_INPUT2.to_ne_bytes());
        assert_eq!(&input[4..6], &3u16.to_ne_bytes());
        assert_eq!(&input[6..9], &[0x01, 0x02, 0x10]);
        // Whole payload + union tail must be strictly initialized to zero (never uninit garbage).
        assert!(input[9..].iter().all(|&b| b == 0));
    }
}
