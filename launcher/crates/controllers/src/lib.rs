//! Controllers: the built-in and connected gamepads as apps see them ([`inputd`]), and the handheld as
//! a Bluetooth gamepad and voice remote ([`bt_remote`]).

gizlet_base::same_target!();

pub mod bt_remote;
pub mod inputd;
